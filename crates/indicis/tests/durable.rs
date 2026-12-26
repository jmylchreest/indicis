//! Durable ranked search, snapshot and failure tests.
use indicis::{
    Changes, Database, Error, FileStore, Key, Options, Record, Request, Storage, Weights,
};
#[test]
fn commit_reopen_compact_rollback() {
    let tmp = tempfile::tempdir().expect("private");
    let open = || FileStore::open(tmp.path()).expect("store");
    let mut db = Database::create(open(), Weights::default(), Options::default()).expect("create");
    let q = Request::literal("alpha");
    let mut changes = Changes::default();
    changes.records.push(Record::new("a", "1", "alpha"));
    let first = db.commit(1, changes).expect("commit");
    assert_eq!(first, 2);
    assert!(matches!(
        db.commit(1, Changes::default()),
        Err(Error::Cancelled)
    ));
    drop(db);
    let mut db = Database::open(open(), Options::default()).expect("open");
    assert_eq!(db.search(&q, |_, _| true).expect("rank").total, 1);
    let mut changes = Changes::default();
    changes.delete.push(Key {
        namespace: "a".into(),
        id: "1".into(),
    });
    db.commit(first, changes).expect("delete");
    assert_eq!(db.search(&q, |_, _| true).expect("empty").total, 0);
    db.rollback(3, 2).expect("rollback");
    db.compact(4).expect("compact");
    assert_eq!(db.search(&q, |_, _| true).expect("rank").total, 1);
    assert!(db.collect(5, 1, false).expect("preview") > 0);
    db.collect(5, 1, true).expect("gc");
    assert!(db.rollback(5, 2).is_err());
    assert_eq!(db.verify().expect("verify"), 1);
}

struct Interrupted(FileStore, std::rc::Rc<std::cell::Cell<bool>>);
impl Storage for Interrupted {
    fn list(&self) -> Result<Vec<String>, Error> {
        self.0.list()
    }
    fn get(&self, k: &str) -> Result<zeroize::Zeroizing<Vec<u8>>, Error> {
        self.0.get(k)
    }
    fn create(&mut self, k: &str, v: &[u8]) -> Result<(), Error> {
        if k.starts_with("commit-") && self.1.get() {
            return Err(Error::Unavailable);
        }
        self.0.create(k, v)
    }
    fn remove(&mut self, k: &str) -> Result<(), Error> {
        self.0.remove(k)
    }
}
#[test]
fn interruption_keeps_previous_commit() {
    let tmp = tempfile::tempdir().expect("private");
    let stop = std::rc::Rc::new(std::cell::Cell::new(false));
    let mut db = Database::create(
        Interrupted(FileStore::open(tmp.path()).expect("store"), stop.clone()),
        Weights::default(),
        Options::default(),
    )
    .expect("create");
    assert!(FileStore::open(tmp.path()).is_err());
    stop.set(true);
    let batch = || Changes {
        records: vec![Record::new("a", "1", "x")],
        delete: vec![],
    };
    assert!(db.commit(1, batch()).is_err());
    drop(db);
    let mut db = Database::open(
        FileStore::open(tmp.path()).expect("lease"),
        Options::default(),
    )
    .expect("reopen");
    assert_eq!(db.verify().expect("check"), 0);
    assert_eq!(db.commit(1, batch()).expect("retry"), 2);
    assert_eq!(db.verify().expect("check"), 1);
    assert_eq!(
        db.search_at(1, &Request::default(), |_, _| true)
            .expect("old")
            .total,
        0
    );
}

#[test]
fn pruning_matches_scan_and_verification_bypasses_cache() {
    let tmp = tempfile::tempdir().expect("dir");
    let records: Vec<_> = (0..128)
        .map(|i| Record::new("a", i.to_string(), format!("cmd {i} 東京")))
        .collect();
    let mut scan = indicis::Index::new(Weights::default()).expect("oracle");
    for r in &records {
        scan.upsert(r.clone()).expect("valid");
    }
    let mut db = Database::import(
        FileStore::open(tmp.path()).expect("store"),
        Weights::default(),
        Options {
            compression: 0,
            cache_blocks: 256,
        },
        records,
    )
    .expect("publish");
    for term in ["東京", "0", "cmd 13", "117 cmd", "none", ""] {
        let q = Request::literal(term);
        let expected = scan.search(&q, |_, id| id != "7").expect("scan");
        let out = db.search(&q, |_, id| id != "7").expect("ranked");
        assert_eq!(out.total, expected.total);
        assert_eq!(
            serde_json::to_value(out.hits).expect("json"),
            serde_json::to_value(expected.hits).expect("json")
        );
    }
    assert_eq!(
        db.explain(&Request::literal("none"))
            .expect("plan")
            .candidates,
        0
    );
    let file = std::fs::read_dir(tmp.path())
        .expect("list")
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("block-"))
        .expect("object");
    std::fs::write(file.path(), b"broken").expect("corrupt");
    assert!(db.verify().is_err());
    assert!(db.collect(1, 1, true).is_err());
}

#[test]
fn corrupt_head_needs_explicit_recovery() {
    let tmp = tempfile::tempdir().expect("dir");
    let store = || FileStore::open(tmp.path()).expect("lease");
    let opt = Options::default();
    let mut db = Database::import(
        store(),
        Weights::default(),
        opt,
        vec![Record::new("a", "1", "old")],
    )
    .expect("import");
    db.commit(1, Changes::default()).expect("commit");
    drop(db);
    std::fs::write(tmp.path().join("commit-2"), b"broken").expect("damage");
    assert!(Database::open(store(), opt).is_err());
    assert!(Database::recover(store(), opt, 3, 1).is_err());
    let mut db = Database::recover(store(), opt, 2, 1).expect("explicit");
    assert_eq!(db.generation(), 3);
    assert_eq!(db.verify().expect("verified"), 1);
}

#[test]
fn binary_pages_match_scan_before_and_after_compaction() {
    let tmp = tempfile::tempdir().expect("dir");
    let mut oracle = indicis::Index::default();
    let mut rows = Vec::new();
    for i in 0..9000 {
        let mut r = Record::new(
            format!("n{}", i % 3),
            i.to_string(),
            format!("cmd {} λ", i % 317),
        );
        r.time = i % 61;
        r.fields.insert("shell".into(), "zsh".into());
        r.numbers.insert("exit".into(), i % 2);
        r.tags.insert("labels".into(), vec!["public".into()]);
        r.metrics.insert("ms".into(), vec![1, 2]);
        r.nulls.insert("cwd".into());
        r.vectors.insert("vec".into(), vec![1., 0.]);
        oracle.upsert(r.clone()).expect("row");
        rows.push(r);
    }
    let mut db = Database::import(
        FileStore::open(tmp.path()).expect("store"),
        Weights::default(),
        Options::default(),
        rows,
    )
    .expect("import");
    db.compact(1).expect("rewrite");
    assert_eq!(db.verify().expect("check"), 9000);
    assert!(matches!(
        db.search_until(&Request::default(), |_, _| true, || true),
        Err(Error::Cancelled)
    ));
    for input in [
        r#"{"text":"λ 117","offset":3}"#,
        r#"{"text":"cmd","order":"recent","limit":8}"#,
        r#"{"text":"cmd","order":"recent","distinct":true,"offset":7}"#,
        r#"{"text":"λ","filter":{"all":[{"eq":["labels","public"]},{"range":["exit",0,0]},{"null":"cwd"}]}}"#,
        r#"{"text":"","limit":0}"#,
        r#"{"text":"cmd 12","highlight":true}"#,
    ] {
        let q = serde_json::from_str(input).expect("request");
        let allow = |ns: &str, id: &str| ns != "n1" && id != "6";
        let mut expected = oracle.search(&q, allow).expect("oracle");
        let got = db.search(&q, allow).expect("query");
        expected.generation = got.generation;
        assert_eq!(
            serde_json::to_value(got).expect("json"),
            serde_json::to_value(expected).expect("json")
        );
    }
}

#[cfg(feature = "encrypted")]
#[test]
fn encrypted_store_reads_v002_object() {
    // Generated with v0.0.2 using a synthetic key and the original ISE1 writer.
    let name = "block-e9889c0076099581abdc2e7fb5c7be53eb63eebbfdd8aa3b8ea5a2fe298ff95e";
    let bytes: &[u8] = &[
        73, 83, 69, 49, 86, 90, 25, 136, 61, 164, 207, 17, 5, 148, 117, 140, 246, 53, 159, 73, 143,
        106, 127, 1, 2, 89, 86, 178, 219, 217, 26, 68, 48, 98, 170, 111, 214, 186, 152, 214, 249,
        228, 72, 255, 236, 149,
    ];
    let dir = tempfile::tempdir().expect("private");
    std::fs::write(dir.path().join(name), bytes).expect("fixture");
    let store = indicis::Encrypted::new(FileStore::open(dir.path()).expect("lease"), &[42; 32])
        .expect("keys");
    assert_eq!(store.block_id(b"indicis v0.0.2"), name);
    assert_eq!(
        store.get(name).expect("decrypt").as_slice(),
        b"indicis v0.0.2"
    );
}

#[cfg(feature = "encrypted")]
#[test]
fn sealed_store_authenticates_names_content_and_key() {
    use indicis::Encrypted;
    let tmp = tempfile::tempdir().expect("dir");
    let store = |key| {
        Encrypted::new(FileStore::open(tmp.path()).expect("lease"), &[key; 32]).expect("keys")
    };
    let opt = Options {
        compression: 0,
        cache_blocks: 0,
    };
    let mut db = Database::import(
        store(1),
        Weights::default(),
        opt,
        vec![Record::new("a", "1", "private-canary")],
    )
    .expect("publish");
    db.compact(1).expect("reuse");
    drop(db);
    for item in std::fs::read_dir(tmp.path()).expect("files").flatten() {
        let raw = std::fs::read(item.path()).expect("read");
        assert!(!raw.windows(14).any(|s| s == b"private-canary"));
    }
    assert!(Database::open(store(2), opt).is_err());
    let mut db = Database::open(store(1), opt).expect("reopen");
    assert_eq!(
        db.search(&Request::literal("private"), |_, _| true)
            .expect("lookup")
            .total,
        1
    );
    drop(db);
    let mut backend = store(1);
    backend.create("example", b"value").expect("write");
    std::fs::copy(tmp.path().join("example"), tmp.path().join("moved")).expect("move");
    assert!(backend.get("moved").is_err());
    let path = tmp.path().join("example");
    let mut data = std::fs::read(&path).expect("read");
    data[16] ^= 1;
    std::fs::write(path, data).expect("damage");
    assert!(backend.get("example").is_err());
}

#[test]
fn failed_generation_does_not_return_partial_results() {
    let tmp = tempfile::tempdir().expect("dir");
    let mut db = Database::import(
        FileStore::open(tmp.path()).expect("lease"),
        Weights::default(),
        Options::default(),
        (0..256)
            .map(|i| Record::new("a", i.to_string(), "git"))
            .collect(),
    )
    .expect("store");
    for query in [
        Request::literal("git"),
        Request::parse("git").expect("syntax"),
    ] {
        let calls = std::cell::Cell::new(0);
        let result = db.search_until(
            &query,
            |_, _| true,
            || {
                calls.set(calls.get() + 1);
                calls.get() > 3
            },
        );
        assert!(matches!(result, Err(Error::Cancelled)));
    }
    assert!(matches!(
        db.search_batch_until(&[Request::default()], |_, _| true, || true),
        Err(Error::Cancelled)
    ));
    let bad = Changes {
        records: vec![
            Record::new("a", "new", "valid"),
            Record::new("a", "", "bad"),
        ],
        delete: vec![],
    };
    assert!(db.commit(1, bad).is_err());
    assert_eq!(db.generation(), 1);
    assert_eq!(db.verify().expect("verify"), 256);
}

#[test]
fn optimised_pages_preserve_authority_counts_and_ties() {
    let tmp = tempfile::tempdir().expect("dir");
    let rows = (0..40000)
        .map(|i| {
            let mut r = Record::new("n", i.to_string(), format!("git row{} λ", i % 811));
            r.time = i % 233;
            r
        })
        .collect();
    let mut db = Database::import(
        FileStore::open(tmp.path()).expect("store"),
        Weights::default(),
        Options::default(),
        rows,
    )
    .expect("import");
    db.compact(1).expect("compact");
    for term in ["git", "λ", "row9", "row12", "git 7", "it", "absent", ""] {
        let mut q = Request::literal(term);
        q.order = indicis::Order::Recent;
        q.offset = 7;
        let expected = db.search(&q, |_, _| true).expect("full");
        let actual = db.search_all(&q).expect("accelerated");
        assert_eq!(
            serde_json::to_value(actual).expect("json"),
            serde_json::to_value(expected).expect("json")
        );
        let allow = |_: &str, id: &str| id.ends_with('7');
        let keys = db.recent(&q, allow, || false).expect("keys");
        let scoped = db.search(&q, allow).expect("scoped");
        assert_eq!(
            keys.iter().map(|r| &r.id).collect::<Vec<_>>(),
            scoped.hits.iter().map(|h| &h.id).collect::<Vec<_>>()
        );
    }
    let mut q = Request::literal("git");
    q.order = indicis::Order::Recent;
    db.commit(
        2,
        Changes {
            records: vec![Record::new("n", "0", "other")],
            delete: vec![],
        },
    )
    .expect("commit");
    assert_eq!(db.search_all(&q).expect("new").total, 39999);
    db.rollback(3, 2).expect("rollback");
    assert_eq!(db.search_all(&q).expect("restored").total, 40000);
    db.collect(4, 1, true).expect("collect");
    assert_eq!(db.verify().expect("verify"), 40000);
    let manifest = std::fs::read(tmp.path().join("commit-4")).expect("manifest");
    let json: serde_json::Value = serde_json::from_slice(&manifest[32..]).expect("catalogue");
    let ids = json["catalog"]["ids"].as_str().expect("frequency block");
    std::fs::write(tmp.path().join(ids), b"broken").expect("damage");
    assert!(db.search_all(&q).is_err());
    assert!(db.verify().is_err());
}

#[cfg(all(feature = "lz4", feature = "zstd"))]
#[test]
fn codec_migration() {
    let tmp = tempfile::tempdir().expect("dir");
    let store = || FileStore::open(tmp.path()).expect("lease");
    let mut db = Database::create(store(), Weights::default(), Options::default()).expect("init");
    for (i, codec) in ["lz4", "zstd"].iter().enumerate() {
        drop(db);
        let options =
            serde_json::from_value(serde_json::json!({"compression":codec})).expect("config");
        db = Database::open(store(), options).expect("open");
        db.commit(
            db.generation(),
            Changes {
                records: vec![Record::new("n", i.to_string(), "git")],
                delete: vec![],
            },
        )
        .expect("commit");
        assert_eq!(db.verify().expect("verify"), i + 1);
    }
    drop(db);
    let mut db = Database::open(store(), Options::default()).expect("reopen");
    assert_eq!(db.compression(), Options::ZSTD);
    db.compact(3).expect("zstd");
    assert_eq!(db.verify().expect("verify"), 2);
}

#[test]
fn index_codec_tracks_successful_generations() {
    let tmp = tempfile::tempdir().expect("dir");
    let store = || FileStore::open(tmp.path()).expect("lease");
    let auto = Options::default();
    let raw: Options = serde_json::from_str(r#"{"compression":"raw"}"#).expect("raw");
    let db = Database::import(
        store(),
        Weights::default(),
        auto,
        vec![Record::new("n", "1", "git"), Record::new("n", "2", "git")],
    )
    .expect("import");
    let default = db.compression();
    assert_eq!(
        default,
        if cfg!(feature = "lz4") {
            Options::LZ4
        } else if cfg!(feature = "gzip") {
            1
        } else if cfg!(feature = "zstd") {
            Options::ZSTD
        } else {
            0
        }
    );
    drop(db);
    let mut db = Database::open(store(), raw).expect("override");
    assert!(db.compact(0).is_err());
    drop(db);
    assert_eq!(
        Database::open(store(), auto)
            .expect("unchanged")
            .compression(),
        default
    );
    let mut db = Database::open(store(), raw).expect("override");
    db.compact(1).expect("convert");
    drop(db);
    let mut db = Database::open(
        store(),
        serde_json::from_str(r#"{"cache_blocks":2}"#).expect("cache"),
    )
    .expect("open");
    assert_eq!(db.compression(), 0);
    let mut q = Request::literal("git");
    q.order = indicis::Order::Recent;
    assert_eq!(db.search_all(&q).expect("hits").hits[0].frequency, 2);
    db.commit(2, Changes::default()).expect("commit");
    assert_eq!(db.verify().expect("check"), 2);
    db.rollback(3, 1).expect("rollback");
    assert_eq!(db.compression(), default);
    drop(db);
    let db = Database::recover(store(), auto, 4, 2).expect("recovery");
    assert_eq!(db.compression(), 0);
}

#[test]
fn disabled_codecs_cannot_publish() {
    for (level, enabled) in [
        (1, cfg!(feature = "gzip")),
        (Options::LZ4, cfg!(feature = "lz4")),
        (Options::ZSTD, cfg!(feature = "zstd")),
        (99, false),
    ] {
        if !enabled {
            let tmp = tempfile::tempdir().expect("tmp");
            let db = Database::create(
                FileStore::open(tmp.path()).expect("store"),
                Weights::default(),
                Options {
                    compression: level,
                    cache_blocks: 0,
                },
            );
            assert!(db.is_err());
            assert!(!tmp.path().join("commit-1").exists());
        }
    }
}

#[test]
fn postponed_collection_rechecks_generation_and_live_readers() {
    let dir = tempfile::tempdir().expect("dir");
    let files = || FileStore::open(dir.path()).expect("writer");
    let mut db = Database::create(files(), Weights::default(), Options::default()).expect("create");
    let old = db
        .commit(
            1,
            Changes {
                records: vec![Record::new("docs", "a", "old")],
                ..Changes::default()
            },
        )
        .expect("commit");
    let reader = FileStore::open_readonly(dir.path()).expect("reader");
    let lease = reader.acquire_lease(old).expect("pin");
    let next = db
        .commit(
            old,
            Changes {
                records: vec![Record::new("docs", "a", "new")],
                ..Changes::default()
            },
        )
        .expect("change");
    drop(db);
    let mut db = Database::open(files(), Options::default()).expect("reopen");
    assert_eq!(db.collect(old, 1, true), Err(Error::Cancelled));
    db.collect(next, 1, true).expect("collect");
    assert_eq!(db.snapshots().expect("versions"), vec![old, next]);
    drop(lease);
    db.collect(next, 1, true).expect("retry");
    assert_eq!(db.snapshots().expect("versions"), vec![next]);
    assert_eq!(db.verify(), Ok(1));
}
