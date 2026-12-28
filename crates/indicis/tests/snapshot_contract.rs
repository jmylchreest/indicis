//! Portable references and host-owned retention.
use indicis::{
    Changes, Database, Error, FileStore, Options, Record, Weights, create_overlay,
    describe_snapshot, export_snapshot, snapshot_capabilities, verify_contract,
};
use sha2::{Digest, Sha256};
use std::{cell::Cell, fs};

#[test]
fn portable_contract_vector_and_negotiation() {
    let dir = tempfile::tempdir().expect("store");
    let data = br#"{"version":1,"generation":1,"weights":{}}"#;
    let mut bytes = Sha256::digest(data).to_vec();
    bytes.extend(data);
    fs::write(dir.path().join("commit-1"), bytes).expect("root");
    let file = dir.path().join("refs");
    let contract =
        describe_snapshot(dir.path(), 1, "example", Some(&file), || false).expect("contract");
    assert_eq!(
        contract.inventory_digest,
        "0729c7a271ce612481b02db9bc603e35e09c93b5a1307cf74d8419f529554dda"
    );
    assert_eq!(contract.required, ["manifest-1", "raw"]);
    assert_eq!(contract.root_bytes, 73);
    let lines = fs::read(&file).expect("inventory");
    assert_eq!(
        Sha256::digest(&lines)
            .iter()
            .fold(String::new(), |mut s, b| {
                use std::fmt::Write;
                write!(s, "{b:02x}").expect("hex");
                s
            }),
        contract.inventory_digest
    );
    assert_eq!(
        describe_snapshot(dir.path(), 1, "other", Some(&file), || false),
        Err(Error::AlreadyExists)
    );
    assert_eq!(fs::read(&file).expect("preserved"), lines);
    verify_contract(dir.path(), &contract, || false).expect("verified");
    let mut wrong = contract.clone();
    wrong.required.push("future".into());
    assert_eq!(
        verify_contract(dir.path(), &wrong, || panic!("should negotiate first")),
        Err(Error::Unavailable)
    );
    wrong = contract.clone();
    wrong.version = 2;
    assert_eq!(
        verify_contract(dir.path(), &wrong, || false),
        Err(Error::Unavailable)
    );
    wrong = contract.clone();
    wrong.root_bytes = u64::MAX;
    assert_eq!(
        verify_contract(dir.path(), &wrong, || false),
        Err(Error::Limit)
    );
    wrong = contract.clone();
    wrong.collection = "different".into();
    assert_eq!(
        verify_contract(dir.path(), &wrong, || false),
        Err(Error::Invalid)
    );
    wrong = contract.clone();
    wrong.required.clear();
    assert_eq!(
        verify_contract(dir.path(), &wrong, || false),
        Err(Error::Invalid)
    );
    wrong = contract;
    wrong.decoded_bytes += 1;
    assert_eq!(
        verify_contract(dir.path(), &wrong, || false),
        Err(Error::Invalid)
    );
}

#[test]
fn retained_contract_survives_collection_and_export() {
    let dir = tempfile::tempdir().expect("source");
    let copy = tempfile::tempdir().expect("copy");
    let private = tempfile::tempdir().expect("private");
    let rows = (0..500)
        .map(|id| Record::new("ns", id.to_string(), "shared value"))
        .collect();
    let mut db = Database::import(
        FileStore::open(dir.path()).expect("writer"),
        Weights::default(),
        Options::default(),
        rows,
    )
    .expect("import");
    db.split_partition(1, 0).expect("split");
    db.partition_summaries(2, true).expect("summaries");
    let g = db.publish_postings().expect("postings");
    let reader = FileStore::open_readonly(dir.path()).expect("reader");
    let pin = reader.acquire_lease(g).expect("pin");
    let out = copy.path().join("references");
    let calls = Cell::new(0);
    let stopped = describe_snapshot(dir.path(), g, "docs", Some(&out), || {
        calls.set(calls.get() + 1);
        calls.get() == 5
    });
    assert_eq!(stopped, Err(Error::Cancelled));
    assert_eq!(fs::read_dir(copy.path()).expect("list").count(), 0);
    let contract =
        describe_snapshot(dir.path(), g, "docs", Some(&out), || false).expect("contract");
    assert_eq!(contract.manifest, 3);
    let caps = snapshot_capabilities();
    assert!(contract.required.iter().all(|name| caps.contains(name)));
    for name in ["summaries-1", "idir-1", "irb5", "ipst-2"] {
        assert!(contract.required.iter().any(|s| s == name), "{contract:?}");
    }
    let report = export_snapshot(dir.path(), copy.path(), g, || false).expect("export");
    assert_eq!(report.verified_bytes, contract.stored_bytes);
    assert_eq!(report.verified_objects, contract.objects);
    assert_eq!(report.root_digest, contract.root_digest);
    let next = db
        .commit(
            g,
            Changes {
                records: vec![Record::new("ns", "1", "replacement")],
                delete: vec![],
            },
        )
        .expect("advance");
    db.collect(next, 1, true).expect("gc");
    verify_contract(dir.path(), &contract, || false).expect("old pin");
    drop(pin);
    db.collect(next, 1, true).expect("gc");
    assert!(verify_contract(dir.path(), &contract, || false).is_err());
    verify_contract(copy.path(), &contract, || false).expect("independent");
    create_overlay(
        copy.path(),
        private.path(),
        g,
        &contract.root_digest,
        || false,
    )
    .expect("fork");
    let fork =
        describe_snapshot(private.path(), 1, "private", None, || false).expect("fork contract");
    verify_contract(private.path(), &fork, || false).expect("resolved");
    let entries = fs::read_to_string(out).expect("inventory");
    let block = entries
        .lines()
        .find(|s| s.contains("block-"))
        .expect("block");
    let value: serde_json::Value = serde_json::from_str(block).expect("json");
    let path = copy.path().join(value["name"].as_str().expect("name"));
    fs::remove_file(path).expect("missing object");
    assert!(verify_contract(copy.path(), &contract, || false).is_err());
    verify_contract(private.path(), &fork, || false).expect("independent base");
}

#[test]
fn concrete_codec_requirements_and_root_substitution() {
    let available = snapshot_capabilities();
    for (level, name) in [
        (0, "raw"),
        (1, "gzip"),
        (Options::LZ4, "lz4"),
        (Options::ZSTD, "zstd"),
    ] {
        let options = Options {
            compression: level,
            ..Options::default()
        };
        assert_eq!(
            options.validate().is_ok(),
            available.iter().any(|v| v == name)
        );
        if options.validate().is_err() {
            continue;
        }
        let source = tempfile::tempdir().expect("source");
        let other = tempfile::tempdir().expect("other");
        for (store, text) in [(&source, "one"), (&other, "two")] {
            Database::import(
                FileStore::open(store.path()).expect("writer"),
                Weights::default(),
                options,
                vec![Record::new("ns", "1", text)],
            )
            .expect("import");
        }
        let contract =
            describe_snapshot(source.path(), 1, "example", None, || false).expect("contract");
        assert!(contract.required.iter().any(|v| v == name));
        verify_contract(source.path(), &contract, || false).expect("verify");
        assert_eq!(
            verify_contract(other.path(), &contract, || false),
            Err(Error::Invalid)
        );
    }
}
