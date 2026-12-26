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
