//! A shared base must never restore private deletions during reads or maintenance.
use indicis::{
    Changes, CollectionReader, CompactionBudget, Database, Error, FileStore, Index, Key,
    OpenOptions, Options, Record, Request, Residency, Storage, Weights, create_overlay,
    export_snapshot, verify_snapshot,
};
use std::{fs, path::Path};

fn row(id: &str, text: &str, colour: &str) -> Record {
    let mut r = Record::new("ns", id, text);
    r.fields.insert("colour".into(), colour.into());
    r
}
fn key(id: &str) -> Key {
    Key {
        namespace: "ns".into(),
        id: id.into(),
    }
}
fn open(path: &Path) -> Database<FileStore> {
    Database::open(FileStore::open(path).expect("file"), Options::default()).expect("db")
}
fn fork(path: &Path, n: u64) -> tempfile::TempDir {
    let dst = tempfile::tempdir().expect("overlay");
    let digest = verify_snapshot(path, n, || false)
        .expect("verify")
        .root_digest;
    let r = create_overlay(path, dst.path(), n, &digest, || false).expect("fork");
    assert_eq!(r.copied_objects, 1);
    assert_eq!(r.root_digest, digest);
    dst
}
fn check(db: &mut Database<FileStore>) {
    let mut oracle = Index::default();
    for r in [
        row("a", "private", "blue"),
        row("c", "needle third", "blue"),
        row("d", "needle fourth", "green"),
    ] {
        oracle.upsert(r).expect("oracle");
    }
    for text in ["needle", "private", ""] {
        let mut q = Request::literal(text);
        q.group = Some("colour".into());
        let mut got = db
            .search(&q, |_, id| {
                assert_ne!(id, "b");
                true
            })
            .expect("rank");
        let want = oracle.search(&q, |_, _| true).expect("scan");
        got.generation = want.generation;
        assert_eq!(
            serde_json::to_value(got).expect("actual"),
            serde_json::to_value(want).expect("expected")
        );
    }
    let q = Request::literal("needle");
    let got = db.search(&q, |_, id| id != "a").expect("authorised");
    assert_eq!(got.total, 2);
    assert_eq!(db.verify().expect("verify"), 3);
}

#[test]
fn private_changes_survive_collection_pins_compaction_and_export() {
    let source = tempfile::tempdir().expect("source");
    let mut writer = Database::import(
        FileStore::open(source.path()).expect("store"),
        Weights::default(),
        Options::default(),
        vec![
            row("a", "needle first", "red"),
            row("b", "needle second", "red"),
            row("c", "needle third", "blue"),
        ],
    )
    .expect("create");
    writer.split_partition(1, 0).expect("split");
    writer.publish_postings_checked(2).expect("postings");
    let private = fork(source.path(), 3);
    let peer = fork(source.path(), 3);
    let path = private.path();
    check_sharing(source.path(), path);
    writer
        .commit(
            3,
            Changes {
                records: vec![],
                delete: vec![key("a"), key("b"), key("c")],
            },
        )
        .expect("clear");
    writer.collect(4, 1, true).expect("collect source");
    drop(writer);
    source.close().expect("remove source");
    let mut db = open(path);
    let pin = db
        .pin(&db.resident(|_, _| true).expect("resident"))
        .expect("pin");
    db.commit(
        1,
        Changes {
            records: vec![
                row("a", "private", "blue"),
                row("d", "needle fourth", "green"),
            ],
            delete: vec![key("b")],
        },
    )
    .expect("update");
    check(&mut db);
    assert!(db.collect(2, 1, true).is_err());
    assert_eq!(
        pin.view()
            .search(&Request::literal("needle"))
            .expect("pinned")
            .total,
        3
    );
    drop(pin);
    drop(db);
    let mut db = open(path);
    check(&mut db);
    compact_one(&mut db);
    check(&mut db);
    db.rollback(3, 1).expect("base");
    assert_eq!(
        db.search(&Request::literal("needle"), |_, _| true)
            .expect("restored")
            .total,
        3
    );
    db.rollback(4, 2).expect("restore changes");
    let lease = FileStore::open_readonly(path)
        .expect("reader")
        .acquire_lease(2)
        .expect("lease");
    db.collect(5, 1, true).expect("collect");
    assert_eq!(db.snapshots().expect("retained"), [2, 5]);
    drop(lease);
    db.collect(5, 1, true).expect("collect");
    check(&mut db);
    let copy = tempfile::tempdir().expect("export");
    let exported = export_snapshot(path, copy.path(), 5, || false).expect("flatten");
    assert_eq!(
        exported.root_digest,
        verify_snapshot(path, 5, || false)
            .expect("logical digest")
            .root_digest
    );
    assert!(!copy.path().join(".indicis-base").exists());
    drop(db);
    private.close().expect("remove overlay");
    check(&mut open(copy.path()));
    assert_eq!(
        open(peer.path())
            .search(&Request::literal("needle"), |_, _| true)
            .expect("peer")
            .total,
        3
    );
}

#[test]
fn empty_leaf_stays_deleted_until_reinserted() {
    let source = tempfile::tempdir().expect("dir");
    let _db = Database::import(
        FileStore::open(source.path()).expect("store"),
        Weights::default(),
        Options::default(),
        vec![row("b", "secret", "red")],
    )
    .expect("create");
    let private = fork(source.path(), 1);
    let path = private.path();
    let mut db = open(path);
    db.commit(
        1,
        Changes {
            records: vec![row("b", "ignored", "green")],
            delete: vec![key("b")],
        },
    )
    .expect("delete wins");
    drop(db);
    let data = fs::read(path.join("commit-2")).expect("delta");
    assert!(data.starts_with(b"IOV1"));
    let delta: serde_json::Value = serde_json::from_slice(&data[36..]).expect("decode");
    assert_eq!(delta["tombstones"].as_array().expect("tombstones").len(), 1);
    let mut db = open(path);
    assert_eq!(db.verify().expect("empty"), 0);
    db.publish_directory(2).expect("upgrade");
    drop(db);
    let mut db = open(path);
    assert_eq!(db.verify().expect("empty"), 0);
    db.commit(
        3,
        Changes {
            records: vec![row("b", "new", "blue")],
            delete: vec![],
        },
    )
    .expect("restore");
    for residency in [
        Residency::Full,
        Residency::Lazy,
        Residency::Budgeted,
        Residency::Automatic,
    ] {
        let mut reader = CollectionReader::open_snapshot(
            FileStore::open_readonly(path).expect("file"),
            4,
            OpenOptions {
                residency,
                budget: 4 << 20,
                ..OpenOptions::default()
            },
            |_, _| true,
        )
        .expect("open");
        assert_eq!(
            reader
                .search(&Request::literal("secret"))
                .expect("old")
                .total,
            0
        );
        assert_eq!(
            reader.search(&Request::literal("new")).expect("new").total,
            1
        );
    }
}

fn compact_one(db: &mut Database<FileStore>) {
    let tiny = CompactionBudget {
        buckets: 1,
        bytes: 1,
        force: true,
    };
    assert_eq!(db.plan_compaction(tiny).expect("plan").stats().buckets, 0);
    let budget = CompactionBudget {
        buckets: 1,
        bytes: 1 << 20,
        force: true,
    };
    let plan = db.plan_compaction(budget).expect("plan");
    assert_eq!(plan.stats().buckets, 1);
    let prepared = plan.prepare(|_| false).expect("prepare");
    assert!(prepared.stats().written_bytes <= budget.bytes);
    db.publish_compaction(prepared).expect("publish");
}

#[test]
fn cancellation_corruption_and_wrong_identity_never_publish_a_partial_view() {
    let src = tempfile::tempdir().expect("source");
    let dst = tempfile::tempdir().expect("destination");
    let path = dst.path();
    let _db = Database::import(
        FileStore::open(src.path()).expect("store"),
        Weights::default(),
        Options::default(),
        vec![row("a", "needle", "red"), row("b", "second", "blue")],
    )
    .expect("source");
    let digest = verify_snapshot(src.path(), 1, || false)
        .expect("digest")
        .root_digest;
    assert!(matches!(
        create_overlay(src.path(), path, 1, &"0".repeat(64), || false),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        create_overlay(src.path(), path, 1, &digest, || {
            fs::read_dir(path).expect("stage").flatten().any(|e| {
                e.path().is_dir()
                    && fs::read_dir(e.path())
                        .expect("contents")
                        .flatten()
                        .any(|f| f.file_name().to_string_lossy().starts_with("block-"))
            })
        }),
        Err(Error::Cancelled)
    ));
    assert!(!path.join("commit-1").exists());
    assert!(!path.join(".indicis-base").exists());
    create_overlay(src.path(), path, 1, &digest, || false).expect("retry");
    assert!(matches!(
        create_overlay(src.path(), path, 1, &digest, || false),
        Err(Error::AlreadyExists)
    ));
    let mut db = open(path);
    db.split_partition(1, db.locate(&key("a")).partition)
        .expect("split");
    drop(db);
    assert_eq!(open(path).verify().expect("partitioned"), 2);
    let commit = path.join("commit-2");
    let mut raw = fs::read(&commit).expect("delta");
    raw[36] ^= 1;
    fs::write(commit, raw).expect("damage");
    assert!(matches!(
        Database::open(FileStore::open(path).expect("store"), Options::default()),
        Err(Error::Invalid)
    ));
}

#[test]
fn mismatched_base_is_rejected_even_at_the_same_generation() {
    let mut overlays = vec![];
    for text in ["alpha", "beta"] {
        let src = tempfile::tempdir().expect("source");
        let _db = Database::import(
            FileStore::open(src.path()).expect("store"),
            Weights::default(),
            Options::default(),
            vec![row("a", text, "red")],
        )
        .expect("source");
        overlays.push(fork(src.path(), 1));
    }
    let a = overlays[0].path();
    fs::copy(
        overlays[1].path().join(".indicis-base/root"),
        a.join(".indicis-base/root"),
    )
    .expect("substitute");
    assert!(matches!(
        Database::open(FileStore::open(a).expect("store"), Options::default()),
        Err(Error::Invalid)
    ));
}

fn check_sharing(source: &Path, path: &Path) {
    assert!(
        FileStore::open_readonly(path)
            .expect("overlay")
            .list()
            .expect("keys")
            .iter()
            .all(|name| !name.starts_with("block-"))
    );

    let objects = FileStore::open_readonly(source)
        .expect("source")
        .list()
        .expect("objects");
    let block = objects
        .iter()
        .find(|n| n.starts_with("block-"))
        .expect("block");
    let retained = path.join(".indicis-base").join(block);
    assert!(retained.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let base = fs::metadata(source.join(block)).expect("source");
        let link = fs::metadata(retained).expect("retained");
        assert_eq!((base.dev(), base.ino()), (link.dev(), link.ino()));
    }
}

#[test]
fn stream_private_upgrade_preserves_overrides_and_tombstones() -> Result<(), Error> {
    for paged in [false, true] {
        let src = tempfile::tempdir().expect("source");
        let mut writer = Database::import(
            FileStore::open(src.path())?,
            Weights::default(),
            Options::default(),
            vec![
                row("a", "needle first", "red"),
                row("b", "needle second", "red"),
                row("c", "needle third", "blue"),
            ],
        )?;
        if paged {
            writer.split_partition(1, 0)?;
            writer.partition_summaries(2, true)?;
        }
        writer.publish_postings()?;
        let private = fork(src.path(), writer.generation());
        let path = private.path();
        let mut db = open(path);
        db.commit(
            1,
            Changes {
                records: vec![
                    row("a", "private", "blue"),
                    row("d", "needle fourth", "green"),
                ],
                delete: vec![key("b")],
            },
        )?;
        check(&mut db);
        drop(db);
        assert_eq!(
            indicis::commit_ranges(path, 2, Changes::default(), || false)?,
            3
        );
        assert_eq!(
            indicis::commit_ranges(path, 3, Changes::default(), || false)?,
            4
        );
        let mut db = open(path);
        check(&mut db);
        db.rollback(4, 2)?;
        check(&mut db);
    }
    Ok(())
}
