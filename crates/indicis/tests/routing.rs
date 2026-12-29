//! Adaptive partitions are a storage choice. Queries retain logical key order.
use indicis::{
    Changes, CollectionReader, Database, Error, FileStore, Index, Key, OpenOptions, Options,
    Record, Request, Residency, Results, Storage, Weights,
};
use sha2::{Digest, Sha256};
use std::path::Path;

fn records() -> Vec<Record> {
    (0..1200)
        .map(|i| {
            let mut row = Record::new("ns", format!("{i:04}"), format!("needle {}", i % 37));
            row.time = i % 13;
            row
        })
        .collect()
}

fn result(mut r: Results) -> serde_json::Value {
    r.generation = 0;
    serde_json::to_value(r).expect("results")
}

fn oracle(q: &Request) -> serde_json::Value {
    let mut index = Index::default();
    for row in records() {
        index.upsert(row).expect("insert");
    }
    result(index.search(q, |_, _| true).expect("scan"))
}

fn check_readers(path: &Path, n: u64, q: &Request, expected: &serde_json::Value) {
    for residency in [
        Residency::Lazy,
        Residency::Budgeted,
        Residency::Full,
        Residency::Automatic,
    ] {
        let mut reader = CollectionReader::open_snapshot(
            FileStore::open_readonly(path).expect("store"),
            n,
            OpenOptions {
                residency,
                budget: 16 << 20,
                ..OpenOptions::default()
            },
            |_, _| true,
        )
        .expect("reader");
        assert_eq!(&result(reader.search(q).expect("query")), expected);
    }
}

fn manifest(path: &Path, n: u64) -> serde_json::Value {
    let bytes = std::fs::read(path.join(format!("commit-{n}"))).expect("read");
    serde_json::from_slice(&bytes[32..]).expect("manifest")
}

#[test]
fn migrate_paged_with_pins_snapshots_and_rollback() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path();
    let open = || FileStore::open(path).expect("open");
    let mut db = Database::import(open(), Weights::default(), Options::default(), records())
        .expect("import");
    db.publish_directory(1).expect("page");
    db.publish_postings_checked(2).expect("post");
    let q = Request::literal("needle");
    let expected = oracle(&q);
    let old = manifest(path, 3);
    let view = db.resident(|_, _| true).expect("resident");
    let pin = db.pin(&view).expect("pin");
    let lease = FileStore::open_readonly(path)
        .expect("reader")
        .acquire_lease(3)
        .expect("lease");
    assert_eq!(db.split_partition(3, 0).expect("split"), 4);
    let new = manifest(path, 4);
    assert_eq!(new["version"], 3);
    assert_eq!(new["splits"], serde_json::json!([0]));
    for field in ["directory", "postings"] {
        assert!(!old[field]["1"].is_null());
        assert_eq!(old[field]["1"], new[field]["1"]);
        assert!(new[field]["0"].is_null());
    }
    assert_eq!(result(pin.view().search(&q).expect("pin")), expected);
    drop(pin);
    assert_eq!(db.routing().partitions.len(), 33);
    assert_eq!(db.verify().expect("verify"), 1200);
    check_readers(path, 4, &q, &expected);
    db.split_partition(4, 32).expect("nested");
    assert!(matches!(db.merge_partition(5, 0), Err(Error::Invalid)));
    assert!(matches!(db.split_partition(4, 1), Err(Error::Cancelled)));
    db.publish_directory(5).expect("still adaptive");
    db.publish_postings_checked(6).expect("post");
    db.compact(7).expect("compact");
    assert_eq!(db.routing().version, 3);
    let dst = tempfile::tempdir().expect("copy");
    indicis::export_snapshot(path, dst.path(), 8, || false).expect("export");
    db.collect(8, 1, true).expect("collect");
    check_readers(path, 3, &q, &expected);
    check_readers(dst.path(), 8, &q, &expected);
    drop(lease);
    drop(db);
    let mut db = Database::open(open(), Options::default()).expect("reopen");
    db.merge_partition(8, 32).expect("merge child");
    db.merge_partition(9, 0).expect("merge parent");
    assert_eq!(db.routing().version, 2);
    assert_eq!(
        result(db.search(&q, |_, _| true).expect("merged")),
        expected
    );
    db.rollback(10, 8).expect("rollback");
    assert_eq!(db.routing().partitions.len(), 34);
    db.rollback(11, 3).expect("rollback to legacy");
    assert_eq!(db.routing().partitions.len(), 32);
    assert_eq!(db.verify().expect("verify"), 1200);
}

#[test]
fn edits_follow_both_children_and_survive_merge() {
    let dir = tempfile::tempdir().expect("dir");
    let mut db = Database::create(
        FileStore::open(dir.path()).expect("open"),
        Weights::default(),
        Options::default(),
    )
    .expect("create");
    db.split_partition(1, 0).expect("empty split");
    db.commit(
        2,
        Changes {
            records: records(),
            delete: vec![],
        },
    )
    .expect("insert");
    let children: Vec<_> = db
        .routing()
        .partitions
        .into_iter()
        .filter(|p| p.parent == Some(0))
        .collect();
    assert_eq!(children.len(), 2);
    assert!(children.iter().all(|p| p.rows > 0));
    let mut edits = Changes::default();
    for (i, mut row) in records().into_iter().enumerate() {
        if i % 2 == 0 {
            edits.delete.push(Key {
                namespace: row.namespace.clone(),
                id: row.id.clone(),
            });
        } else {
            row.text = "changed".into();
            edits.records.push(row);
        }
    }
    db.commit(3, edits).expect("edit");
    db.merge_partition(4, 0).expect("merge");
    assert_eq!(db.verify().expect("check"), 600);
    for (text, total) in [("needle", 0), ("changed", 600)] {
        assert_eq!(
            db.search(&Request::literal(text), |_, _| true)
                .expect("search")
                .total,
            total
        );
    }
    db.rollback(5, 1).expect("original");
    assert_eq!(db.routing().version, 1);
}

#[test]
fn malformed_routing_never_opens() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path();
    let mut db = Database::create(
        FileStore::open(path).expect("open"),
        Weights::default(),
        Options::default(),
    )
    .expect("create");
    assert!(matches!(
        db.split_partition(1, u64::MAX),
        Err(Error::Invalid)
    ));
    db.split_partition(1, 0).expect("split");
    drop(db);
    let mut root = manifest(path, 2);
    for splits in [vec![], vec![0, 0], vec![1, 0], vec![32], vec![u64::MAX]] {
        root["splits"] = serde_json::json!(splits);
        let bytes = serde_json::to_vec(&root).expect("encode");
        std::fs::write(
            path.join("commit-2"),
            [Sha256::digest(&bytes).as_slice(), &bytes].concat(),
        )
        .expect("stage");
        assert!(matches!(
            Database::open(FileStore::open(path).expect("open"), Options::default()),
            Err(Error::Invalid)
        ));
    }
}

// Fail after the child blocks and directory pages have been staged.
struct Interrupt(FileStore);

impl Storage for Interrupt {
    fn list(&self) -> Result<Vec<String>, Error> {
        self.0.list()
    }
    fn get(&self, name: &str) -> Result<zeroize::Zeroizing<Vec<u8>>, Error> {
        self.0.get(name)
    }
    fn create(&mut self, name: &str, data: &[u8]) -> Result<(), Error> {
        if name == "commit-2" {
            return Err(Error::Unavailable);
        }
        self.0.create(name, data)
    }
    fn remove(&mut self, name: &str) -> Result<(), Error> {
        self.0.remove(name)
    }
}

#[test]
fn interrupted_cutover_preserves_inline_parent_and_allows_retry() {
    let dir = tempfile::tempdir().expect("dir");
    let open = || FileStore::open(dir.path()).expect("store");
    let mut db = Database::import(
        Interrupt(open()),
        Weights::default(),
        Options::default(),
        records(),
    )
    .expect("create");
    assert!(matches!(db.split_partition(1, 0), Err(Error::Unavailable)));
    drop(db);
    let mut db = Database::open(open(), Options::default()).expect("reopen");
    assert_eq!(db.snapshots().expect("history"), [1]);
    assert_eq!(db.routing().version, 1);
    assert_eq!(db.verify().expect("parent"), 1200);
    db.split_partition(1, 0).expect("reuse staged objects");
    assert_eq!(db.verify().expect("children"), 1200);
    let q = Request::literal("needle");
    assert_eq!(
        result(db.search(&q, |_, _| true).expect("search")),
        oracle(&q)
    );
}

#[test]
fn depth_limit_stops_a_single_hot_key_without_wrapping_ids() {
    let dir = tempfile::tempdir().expect("dir");
    let mut db = Database::import(
        FileStore::open(dir.path()).expect("open"),
        Weights::default(),
        Options::default(),
        vec![Record::new("ns", "key", "hot")],
    )
    .expect("create");
    for depth in 5..=62 {
        let map = db.routing();
        let hot = map
            .partitions
            .iter()
            .find(|p| p.rows == 1)
            .expect("hot leaf");
        assert_eq!(hot.depth, depth);
        let outcome = db.split_partition(map.generation, hot.id);
        if depth == 62 {
            assert!(matches!(outcome, Err(Error::Limit)));
        } else {
            outcome.expect("split");
        }
    }
    drop(db);
    let mut db = Database::open(
        FileStore::open(dir.path()).expect("open"),
        Options::default(),
    )
    .expect("deep routing");
    assert_eq!(db.verify().expect("hot key"), 1);
}

#[test]
fn range_commit_preserves_readers_retention_and_rollback() {
    use indicis::{commit_ranges, describe_snapshot, verify_contract};
    let dir = tempfile::tempdir().expect("store");
    let path = dir.path();
    let open = || FileStore::open(path).expect("writer");
    let read = || FileStore::open_readonly(path).expect("reader");
    let mut db = Database::import(open(), Weights::default(), Options::default(), records())
        .expect("import");
    db.split_partition(1, 0).expect("split");
    db.partition_summaries(2, true).expect("summaries");
    db.publish_postings_checked(3).expect("postings");
    let q = Request::literal("needle");
    let expected = oracle(&q);
    assert_eq!(
        commit_ranges(path, 4, Changes::default(), || false),
        Err(Error::Cancelled)
    );
    drop(db);
    let mut reader =
        CollectionReader::open(read(), OpenOptions::default(), |_, _| true).expect("reader");
    let pin = read().acquire_lease(4).expect("lease");
    assert_eq!(
        commit_ranges(path, 3, Changes::default(), || false),
        Err(Error::Expired)
    );
    commit_ranges(path, 4, Changes::default(), || false).expect("upgrade");
    let root = manifest(path, 5);
    assert_eq!(root["version"], 4);
    assert!(root["directory"].is_null());
    assert_eq!(root["ranges"].as_object().expect("roots").len(), 32);
    assert_eq!(reader.refresh().expect("new"), 5);
    check_readers(path, 5, &q, &expected);
    let report = describe_snapshot(path, 5, "test", None, || false).expect("contract");
    assert!(report.required.iter().any(|s| s == "range-1"));
    let copy = tempfile::tempdir().expect("copy");
    indicis::export_snapshot(path, copy.path(), 5, || false).expect("export");
    verify_contract(copy.path(), &report, || false).expect("contract");
    let overlay = tempfile::tempdir().expect("overlay");
    indicis::create_overlay(path, overlay.path(), 5, &report.root_digest, || false)
        .expect("overlay");
    let edits = || Changes {
        records: vec![
            Record::new("ns", "0000", "first"),
            Record::new("ns", "0000", "last"),
        ],
        delete: vec![Key {
            namespace: "ns".into(),
            id: "0001".into(),
        }],
    };
    commit_ranges(path, 5, edits(), || false).expect("edit");
    commit_ranges(overlay.path(), 1, edits(), || false).expect("overlay edit");
    let new = manifest(path, 6);
    assert!(
        root["ranges"]
            .as_object()
            .expect("roots")
            .iter()
            .filter(|(id, name)| new["ranges"][id] != **name)
            .count()
            <= 2
    );
    assert_eq!(result(reader.search(&q).expect("old")), expected);
    assert_eq!(reader.refresh().expect("refresh"), 6);
    assert_eq!(reader.search(&q).expect("new").total, 1198);
    let mut db = Database::open(open(), Options::default()).expect("reopen");
    assert_eq!(db.verify().expect("valid"), 1199);
    db.compact(6).expect("compact");
    db.collect(7, 1, true).expect("collect");
    assert_eq!(db.routing().version, 4);
    check_readers(path, 4, &q, &expected);
    check_readers(copy.path(), 5, &q, &expected);
    let mut fork = Database::open(
        FileStore::open(overlay.path()).expect("fork"),
        Options::default(),
    )
    .expect("fork");
    assert_eq!(
        fork.search_all(&Request::literal("last"))
            .expect("find")
            .total,
        1
    );
    db.rollback(7, 4).expect("rollback");
    assert_eq!(db.routing().version, 3);
    check_readers(path, 8, &q, &expected);
    drop(pin);
}

#[test]
fn range_edits_split_skew_and_fail_closed() {
    use indicis::commit_ranges;
    let tmp = tempfile::tempdir().expect("store");
    let path = tmp.path();
    let open = || FileStore::open(path).expect("open");
    let db = Database::create(open(), Weights::default(), Options::default()).expect("empty");
    let rows: Vec<_> = (0..)
        .map(|i| Key {
            namespace: "ns".into(),
            id: i.to_string(),
        })
        .filter(|k| db.locate(k).partition == 0)
        .take(4097)
        .map(|k| Record::new(k.namespace, k.id, "needle"))
        .collect();
    drop(db);
    let batch = |a: usize, b: usize| Changes {
        records: rows[a..b].to_vec(),
        delete: vec![],
    };
    let staged = || {
        std::fs::read_dir(path)
            .expect("files")
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("range-"))
    };
    assert_eq!(
        commit_ranges(path, 1, batch(0, 4095), staged),
        Err(Error::Cancelled)
    );
    assert!(!path.join("commit-2").exists());
    for (i, (start, end)) in [(0, 4095), (4095, 4096), (4096, 4097)]
        .into_iter()
        .enumerate()
    {
        commit_ranges(path, i as u64 + 1, batch(start, end), || false).expect("write");
        let mut db = Database::open(open(), Options::default()).expect("cold");
        assert_eq!(
            db.routing().partitions.len(),
            if end > 4096 { 33 } else { 32 }
        );
        assert_eq!(db.verify().expect("valid"), end);
    }
    let file = path.join(manifest(path, 4)["ranges"]["0"].as_str().expect("page"));
    std::fs::write(file, b"broken").expect("corrupt");
    assert!(Database::open(open(), Options::default()).is_err());
    assert_eq!(
        commit_ranges(path, 4, batch(0, 1), || false),
        Err(Error::Invalid)
    );
    assert!(!path.join("commit-5").exists());
    let mut recovered = Database::recover(open(), Options::default(), 4, 3).expect("recover");
    assert_eq!(recovered.verify().expect("valid"), 4096);
}

#[test]
fn range_wire_vector_rejects_relocated_nodes() {
    let tmp = tempfile::tempdir().expect("store");
    let path = tmp.path();
    let open = || FileStore::open(path).expect("open");
    let mut db = Database::create(open(), Weights::default(), Options::default()).expect("create");
    db.split_partition(1, 0).expect("empty branch");
    drop(db);
    indicis::commit_ranges(path, 2, Changes::default(), || false).expect("upgrade");
    let name = "range-5da79ac6c96eeb2974ceff17eed23ae23b873d3d755a33a246655757079f0d43";
    assert_eq!(
        std::fs::read(path.join(name)).expect("page"),
        br#"{"id":0,"node":{"branch":[null,null]}}"#
    );
    let mut root = manifest(path, 3);
    assert_eq!(root["ranges"]["0"], name);
    root["ranges"] = serde_json::json!({"1":name});
    let bytes = serde_json::to_vec(&root).expect("encode");
    let mut corrupt = Sha256::digest(&bytes).to_vec();
    corrupt.extend(bytes);
    std::fs::write(path.join("commit-3"), corrupt).expect("relocate");
    assert!(matches!(
        Database::open(open(), Options::default()),
        Err(Error::Invalid)
    ));
}

#[test]
fn range_migration_streams_multiple_blocks_of_one_existing_leaf() {
    let tmp = tempfile::tempdir().expect("store");
    let path = tmp.path();
    let open = || FileStore::open(path).expect("open");
    let rows: Vec<_> = (0..)
        .map(|i| i.to_string())
        .filter(|id| {
            let mut h = Sha256::new();
            h.update(2u64.to_le_bytes());
            h.update(b"ns");
            h.update(id.as_bytes());
            h.finalize()[0].trailing_zeros() >= 5
        })
        .take(8300)
        .map(|id| Record::new("ns", id, "needle"))
        .collect();
    let first = rows[0].id.clone();
    let db =
        Database::import(open(), Weights::default(), Options::default(), rows).expect("import");
    assert_eq!(db.routing().partitions[0].rows, 8300);
    drop(db);
    let edits = Changes {
        delete: vec![Key {
            namespace: "ns".into(),
            id: first,
        }],
        ..Changes::default()
    };
    indicis::commit_ranges(path, 1, edits, || false).expect("migrate");
    let mut db = Database::open(open(), Options::default()).expect("reopen");
    assert!(db.routing().partitions.iter().all(|p| p.rows <= 4096));
    assert_eq!(db.verify().expect("verify"), 8299);
    assert_eq!(
        db.search_all(&Request::literal("needle"))
            .expect("search")
            .total,
        8299
    );
}

#[test]
fn paged_range_open_and_refresh_defer_routing_io() -> Result<(), Error> {
    let tmp = tempfile::tempdir().expect("store");
    let path = tmp.path();
    let mut db = Database::import(
        FileStore::open(path)?,
        Weights::default(),
        Options::default(),
        records(),
    )?;
    db.publish_postings_checked(1)?;
    drop(db);
    indicis::commit_ranges(path, 2, Changes::default(), || false)?;
    let file = path.join(manifest(path, 3)["ranges"]["0"].as_str().expect("range"));
    let bytes = std::fs::read(&file).expect("page");
    std::fs::write(&file, b"damaged").expect("damage");
    let mut reader = CollectionReader::open(
        FileStore::open_readonly(path)?,
        OpenOptions {
            residency: Residency::Lazy,
            ..OpenOptions::default()
        },
        |_, _| true,
    )?;
    let q = Request::literal("needle");
    assert!(matches!(reader.search(&q), Err(Error::Invalid)));
    indicis::commit_ranges(path, 3, Changes::default(), || false)?;
    assert_eq!(reader.refresh()?, 4);
    assert!(matches!(reader.search(&q), Err(Error::Invalid)));
    std::fs::write(file, bytes).expect("restore");
    let (got, stats) = reader.search_with_diagnostics(&q)?;
    assert_eq!(result(got), oracle(&q));
    let stats = stats.paged.expect("paged");
    assert_eq!(stats.published, 32);
    assert_eq!(stats.blocks_visited + stats.blocks_skipped, 32);
    Ok(())
}

#[test]
fn streamed_upgrade_rejects_damaged_or_unreachable_metadata() -> Result<(), Error> {
    let tmp = tempfile::tempdir().expect("store");
    let path = tmp.path();
    let mut db = Database::import(
        FileStore::open(path)?,
        Weights::default(),
        Options::default(),
        records(),
    )?;
    db.split_partition(1, 0)?;
    db.partition_summaries(2, true)?;
    drop(db);
    let original = manifest(path, 3);
    for broken in ["checksum", "summary", "unreachable", "parent"] {
        let mut m = original.clone();
        match broken {
            "summary" => {
                m["summaries"].as_object_mut().expect("map").remove("1");
            }
            "unreachable" => m["splits"] = serde_json::json!([0, 33]),
            "parent" => m["splits"] = serde_json::json!([0, 1]),
            _ => (),
        }
        let data = serde_json::to_vec(&m).expect("json");
        let mut stored = Sha256::digest(&data).to_vec();
        if broken == "checksum" {
            stored[0] ^= 1;
        }
        stored.extend(data);
        std::fs::write(path.join("commit-3"), stored).expect("edit");
        assert_eq!(
            indicis::commit_ranges(path, 3, Changes::default(), || false),
            Err(Error::Invalid)
        );
        assert!(!path.join("commit-4").exists());
    }
    Ok(())
}

#[test]
fn smaller_stream_leaves_preserve_rank_and_edits() {
    use indicis::{commit_ranges, import_stream_with_leaf_rows};
    let dir = tempfile::tempdir().expect("db");
    let scratch = tempfile::tempdir().expect("scratch");
    let import = |n| {
        import_stream_with_leaf_rows(
            dir.path(),
            Weights::default(),
            records().into_iter().map(Ok),
            scratch.path(),
            n,
            || false,
        )
    };
    for bad in [0, 4097] {
        assert_eq!(import(bad), Err(Error::Invalid));
    }
    assert_eq!(import(12), Ok(1));
    let open = || {
        Database::open(
            FileStore::open(dir.path()).expect("file"),
            Options::default(),
        )
        .expect("reader")
    };
    let q = Request::literal("needle");
    {
        let mut db = open();
        assert!(db.routing().partitions.iter().all(|p| p.rows <= 12));
        assert_eq!(
            result(db.search(&q, |_, _| true).expect("search")),
            oracle(&q)
        );
    }
    let edits = Changes {
        records: vec![Record::new("ns", "new", "edit")],
        delete: vec![Key {
            namespace: "ns".into(),
            id: "0000".into(),
        }],
    };
    assert_eq!(commit_ranges(dir.path(), 1, edits, || false), Ok(2));
    let mut db = open();
    assert_eq!(db.search(&q, |_, _| true).expect("search").total, 1199);
}

#[test]
fn range_refresh_keeps_verified_directory_and_posting_pages() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("store");
    let path = dir.path();
    let mut db = Database::import(
        FileStore::open(path)?,
        Weights::default(),
        Options::default(),
        records(),
    )?;
    db.publish_postings_checked(1)?;
    drop(db);
    indicis::commit_ranges(path, 2, Changes::default(), || false)?;
    let pool = std::sync::Arc::new(indicis::MemoryBudget::new(16 << 20));
    let open = || {
        CollectionReader::open(
            FileStore::open_readonly(path)?,
            OpenOptions {
                residency: Residency::Budgeted,
                budget: 8 << 20,
                shared: Some(pool.clone()),
                ..OpenOptions::default()
            },
            |_, _| true,
        )
    };
    let mut warm = open()?;
    let q = Request::literal("needle");
    warm.search(&q)?;
    indicis::commit_ranges(
        path,
        3,
        Changes {
            records: vec![Record::new("ns", "0001", "changed")],
            delete: vec![],
        },
        || false,
    )?;
    assert_eq!(warm.refresh()?, 4);
    let (hits, d) = warm.search_with_diagnostics(&q)?;
    let (cold, dc) = open()?.search_with_diagnostics(&q)?;
    assert_eq!(result(hits), result(cold));
    let d = d.paged.expect("paged");
    let dc = dc.paged.expect("paged");
    eprintln!(
        "warm reads {} hits {} postings {}, cold reads {} postings {}",
        d.directory_reads, d.directory_hits, d.posting_hits, dc.directory_reads, dc.posting_reads
    );
    assert!(d.directory_reads < dc.directory_reads && d.posting_hits > 0);
    warm.trim();
    let (_, d) = warm.search_with_diagnostics(&q)?;
    let d = d.paged.expect("paged");
    assert_eq!(d.posting_hits, 0);
    assert_eq!(d.directory_reads, dc.directory_reads);
    Ok(())
}

struct RouteCounter(FileStore, std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Storage for RouteCounter {
    fn list(&self) -> Result<Vec<String>, Error> {
        self.0.list()
    }
    fn get(&self, name: &str) -> Result<zeroize::Zeroizing<Vec<u8>>, Error> {
        if name.starts_with("range-") {
            self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.0.get(name)
    }
    fn create(&mut self, _: &str, _: &[u8]) -> Result<(), Error> {
        Err(Error::Unavailable)
    }
    fn remove(&mut self, _: &str) -> Result<(), Error> {
        Err(Error::Unavailable)
    }
}

#[test]
fn selective_routing_reuses_only_verified_paths_within_auxiliary_limits() -> Result<(), Error> {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    indicis::import_stream_with_leaf_rows(
        path,
        Weights::default(),
        records().into_iter().map(Ok),
        tmp.path(),
        16,
        || false,
    )?;
    let spec = indicis::SecondaryFields {
        keyword: "text".into(),
        numeric: String::new(),
    };
    let file = tmp.path().join("text");
    let digest = indicis::build_secondary(path, &file, 1, &spec, || false)?;
    let reads = Arc::new(AtomicUsize::default());
    let mut reader = CollectionReader::open(
        RouteCounter(FileStore::open_readonly(path)?, reads.clone()),
        OpenOptions {
            residency: Residency::Budgeted,
            budget: 4 << 20,
            ..OpenOptions::default()
        },
        |_, _| true,
    )?;
    reader.attach_secondary(&file, spec, &digest, || false)?;
    let mut q = Request::literal("needle");
    q.filter = indicis::Filter::Eq("text".into(), "needle 1".into());
    let expected = oracle(&q);
    assert_eq!(result(reader.search(&q)?), expected);
    let first = reads.swap(0, Ordering::Relaxed);
    assert!(first > 0);
    assert_eq!(result(reader.search(&q)?), expected);
    assert_eq!(reads.load(Ordering::Relaxed), 0);
    reader.limit_pages(4 << 20, 0)?;
    for _ in 0..2 {
        assert_eq!(result(reader.search(&q)?), expected);
        assert_eq!(reads.swap(0, Ordering::Relaxed), first);
    }
    Ok(())
}

#[test]
fn point_and_batch_lookups_share_budgeted_routes() -> Result<(), Error> {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    indicis::import_stream_with_leaf_rows(
        dir.path(),
        Weights::default(),
        records().into_iter().map(Ok),
        tmp.path(),
        16,
        || false,
    )?;
    let reads = Arc::new(AtomicUsize::default());
    let mut reader = CollectionReader::open(
        RouteCounter(FileStore::open_readonly(dir.path())?, reads.clone()),
        OpenOptions {
            residency: Residency::Budgeted,
            budget: 4 << 20,
            ..OpenOptions::default()
        },
        |_, id| id != "0007",
    )?;
    let key = |id: &str| Key {
        namespace: "ns".into(),
        id: id.into(),
    };
    let keys = [
        key("0001"),
        key("0007"),
        key("missing"),
        key("0001"),
        key("1123"),
    ];
    let fields = [];
    reads.store(0, Ordering::Relaxed);
    let expected = serde_json::json!([{}, null, null, {}, {}]);
    let batch = |reader: &mut CollectionReader<RouteCounter>| -> Result<_, Error> {
        Ok(serde_json::json!(reader.lookup_many_until(
            &keys,
            &fields,
            || false
        )?))
    };
    let (values, initial) = reader.lookup_many_with_diagnostics_until(&keys, &fields, || false)?;
    assert_eq!(serde_json::json!(values), expected);
    let initial = initial.expect("paged");
    let cold = reads.swap(0, Ordering::Relaxed);
    assert!(cold > 0);
    assert!(initial.directory_reads > 0 && initial.misses > 0 && initial.decoded > 0);
    assert!(initial.rows_examined > 0);
    assert_eq!(initial.blocks_visited as u64, initial.misses + initial.hits);
    assert!(matches!(
        reader.lookup_many_with_diagnostics_until(&keys, &fields, || true),
        Err(Error::Cancelled)
    ));
    let (values, warm) = reader.lookup_many_with_diagnostics_until(&keys, &fields, || false)?;
    assert_eq!(serde_json::json!(values), expected);
    let warm = warm.expect("paged");
    assert!(warm.directory_hits > 0 && warm.hits > 0);
    assert_eq!((warm.directory_reads, warm.misses, warm.decoded), (0, 0, 0));
    assert_eq!(
        serde_json::json!(reader.lookup_until(&keys[0], &fields, || false)?),
        expected[0]
    );
    assert_eq!(batch(&mut reader)?, expected);
    assert_eq!(reads.swap(0, Ordering::Relaxed), 0, "cold reads {cold}");
    reader.limit_pages(4 << 20, 0)?;
    for _ in 0..2 {
        assert_eq!(batch(&mut reader)?, expected);
        assert_eq!(reads.swap(0, Ordering::Relaxed), cold);
    }
    Ok(())
}
