//! Compare parallel pages with an authorised single-index scan.
use indicis::{
    Changes, Database, Error, FileStore, Index, Key, Metric, Options, Order, PartitionRequest,
    Record, Request, Storage, Vector, Weights, search_partitions,
};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

fn page(query: Request, generation: u64) -> PartitionRequest {
    PartitionRequest {
        generation,
        query,
        scope: "collection-a/revision-4".into(),
        workers: 4,
        decoded_bytes: 32 << 20,
        workspace: 8 << 20,
        cursor: None,
    }
}

fn records() -> Vec<Record> {
    (0..420)
        .map(|n| {
            let mut r = Record::new(
                format!("ns-{}", n % 3),
                format!("{n:04}"),
                format!("needle {}", n % 31),
            );
            r.time = n % 7;
            r.fields.insert(
                "colour".into(),
                if n % 2 == 0 { "red" } else { "green" }.into(),
            );
            r.numbers.insert("size".into(), n % 27);
            r.vectors
                .insert("v".into(), vec![1., if n % 3 == 0 { 1. } else { 0. }]);
            r
        })
        .collect()
}

fn allow(ns: &str, id: &str) -> bool {
    ns != "ns-2" && !id.ends_with('4')
}

#[test]
fn all_pages_have_global_scores_counts_and_order() {
    let dir = tempfile::tempdir().expect("dir");
    let mut db = Database::import(
        FileStore::open(dir.path()).expect("store"),
        Weights::default(),
        Options::default(),
        records(),
    )
    .expect("import");
    db.split_partition(1, 0).expect("split");
    db.partition_summaries(2, true).expect("publish");
    let store = FileStore::open_readonly(dir.path()).expect("reader");
    let mut oracle = Index::default();
    for r in records() {
        oracle.upsert(r).expect("insert");
    }
    for (order, distinct, hybrid) in [
        (Order::Relevance, true, false),
        (Order::Recent, false, false),
        (Order::Frequency, true, false),
        (Order::Frecency(23), true, false),
        (Order::Relevance, false, true),
    ] {
        let mut q = Request::literal("needle");
        q.limit = 39;
        q.distinct = distinct;
        q.order = order;
        q.group = Some("colour".into());
        q.stats = Some("size".into());
        q.filter = indicis::Filter::Range("size".into(), 2, 23);
        if hybrid {
            q.vector = Some(Vector {
                field: "v".into(),
                metric: Metric::Dot,
                values: vec![1., 1.],
            });
        }
        let mut req = page(q, 3);
        let mut offset = 0;
        loop {
            let got = search_partitions(&store, &req, allow, || false).expect("parallel");
            assert!(got.stats.workers <= req.workers);
            req.query.offset = offset;
            let mut want = oracle.search(&req.query, allow).expect("scan");
            req.query.offset = 0;
            want.generation = 3;
            assert_eq!(
                serde_json::to_value(&got.result).expect("result"),
                serde_json::to_value(&want).expect("scan")
            );
            offset += want.hits.len();
            let Some(token) = got.next else {
                assert_eq!(offset, if distinct { want.unique } else { want.total });
                break;
            };
            req.cursor = Some(token);
            req.workers = if req.workers == 4 { 1 } else { 4 };
        }
    }
}

#[test]
fn cursor_binds_snapshot_query_and_scope() {
    let dir = tempfile::tempdir().expect("dir");
    let mut db = Database::import(
        FileStore::open(dir.path()).expect("store"),
        Weights::default(),
        Options::default(),
        records(),
    )
    .expect("import");
    let store = FileStore::open_readonly(dir.path()).expect("reader");
    let mut req = page(Request::literal("needle"), 1);
    let run = |request: &PartitionRequest| search_partitions(&store, request, allow, || false);
    let first = run(&req).expect("first");
    req.cursor = Some(first.next.expect("cursor"));
    let second = run(&req).expect("second");
    assert_ne!(first.result.hits[0].id, second.result.hits[0].id);
    db.partition_summaries(1, true).expect("advance");
    req.generation = 2;
    assert!(matches!(run(&req), Err(Error::Expired)));
    req.generation = 1;
    req.query.order = Order::Recent;
    assert!(matches!(run(&req), Err(Error::Expired)));
    req.query.order = Order::Relevance;
    req.scope.push('x');
    assert!(matches!(run(&req), Err(Error::Expired)));
    req.scope.pop();
    assert_eq!(run(&req).expect("replay").next, second.next);
    req.cursor = Some("invalid".into());
    assert!(matches!(run(&req), Err(Error::Expired)));
}

struct CountingStore {
    files: FileStore,
    reads: AtomicUsize,
    fail: bool,
}
impl Storage for CountingStore {
    fn list(&self) -> Result<Vec<String>, Error> {
        panic!("no listing")
    }
    fn get(&self, name: &str) -> Result<zeroize::Zeroizing<Vec<u8>>, Error> {
        self.reads.fetch_add(1, Relaxed);
        if self.fail && name.starts_with("block-") {
            return Err(Error::Unavailable);
        }
        self.files.get(name)
    }
    fn create(&mut self, _: &str, _: &[u8]) -> Result<(), Error> {
        panic!("read only")
    }
    fn remove(&mut self, _: &str) -> Result<(), Error> {
        panic!("read only")
    }
}

#[test]
fn summary_miss_reads_only_root_and_mutations_refresh_it() {
    let dir = tempfile::tempdir().expect("dir");
    let mut db = Database::import(
        FileStore::open(dir.path()).expect("store"),
        Weights::default(),
        Options::default(),
        records(),
    )
    .expect("import");
    db.partition_summaries(1, true).expect("publish");
    let mut store = CountingStore {
        files: FileStore::open_readonly(dir.path()).expect("file"),
        reads: AtomicUsize::new(0),
        fail: false,
    };
    let mut req = page(Request::literal("unicorn"), 2);
    let run =
        |s: &CountingStore, r: &PartitionRequest| search_partitions(s, r, |_, _| true, || false);
    let miss = run(&store, &req).expect("miss");
    assert_eq!(miss.stats.pruned, 32);
    assert_eq!(store.reads.load(Relaxed), 1);
    let mut paged = indicis::PagedReader::open(
        FileStore::open_readonly(dir.path()).expect("reader"),
        indicis::PageOptions {
            cache: 0,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("paged");
    assert_eq!(
        paged
            .search_until(&req.query, |_, _| true, || false)
            .expect("paged miss")
            .total,
        0
    );
    assert_eq!(paged.stats().misses, 0);
    db.commit(
        2,
        Changes {
            records: vec![Record::new("ns", "chosen", "unicorn")],
            delete: vec![],
        },
    )
    .expect("insert");
    req.generation = 3;
    let hit = run(&store, &req).expect("hit");
    assert_eq!(hit.stats.pruned, 31);
    assert_eq!(hit.stats.directories, 1);
    assert_eq!(hit.result.total, 1);
    store.fail = true;
    assert!(matches!(run(&store, &req), Err(Error::Unavailable)));
    store.fail = false;
    db.split_partition(3, 0).expect("split");
    db.compact(4).expect("compact");
    req.generation = 5;
    assert_eq!(run(&store, &req).expect("after split").result.total, 1);
    db.commit(
        5,
        Changes {
            records: vec![],
            delete: vec![Key {
                namespace: "ns".into(),
                id: "chosen".into(),
            }],
        },
    )
    .expect("delete");
    req.generation = 6;
    assert_eq!(run(&store, &req).expect("deleted").stats.blocks, 0);
    db.partition_summaries(6, false).expect("disable");
    req.generation = 7;
    assert!(run(&store, &req).expect("fallback").stats.directories > 0);
    db.rollback(7, 3).expect("rollback");
    req.generation = 8;
    assert_eq!(run(&store, &req).expect("restored").result.total, 1);
}

#[test]
fn global_budgets_and_cancellation_are_all_or_nothing() {
    let dir = tempfile::tempdir().expect("dir");
    let _db = Database::import(
        FileStore::open(dir.path()).expect("store"),
        Weights::default(),
        Options::default(),
        records(),
    )
    .expect("import");
    let store = FileStore::open_readonly(dir.path()).expect("file");
    let run = |r: &PartitionRequest| search_partitions(&store, r, allow, || false);
    let mut req = page(Request::literal("needle"), 1);
    let stats = run(&req).expect("baseline").stats;
    req.decoded_bytes = stats.decoded_bytes - 1;
    assert!(matches!(run(&req), Err(Error::Limit)));
    req.decoded_bytes += 1;
    req.workspace = stats.workspace - 1;
    assert!(matches!(run(&req), Err(Error::Limit)));
    req.workspace += 1;
    assert!(run(&req).is_ok());
    let calls = AtomicUsize::new(0);
    assert!(matches!(
        search_partitions(&store, &req, allow, || calls.fetch_add(1, Relaxed) > 0),
        Err(Error::Cancelled)
    ));
    req.workers = 17;
    assert!(matches!(run(&req), Err(Error::Invalid)));
}

#[test]
fn retained_overlay_pages_cross_the_ten_thousand_hit_window() {
    let source = tempfile::tempdir().expect("source");
    let mut db = Database::import(
        FileStore::open(source.path()).expect("store"),
        Weights::default(),
        Options::default(),
        (0..10_007)
            .map(|i| Record::new("ns", format!("{i:05}"), "repeated"))
            .collect(),
    )
    .expect("import");
    db.partition_summaries(1, true).expect("summaries");
    let digest = indicis::verify_snapshot(source.path(), 2, || false)
        .expect("verify")
        .root_digest;
    let overlay = tempfile::tempdir().expect("overlay");
    indicis::create_overlay(source.path(), overlay.path(), 2, &digest, || false).expect("fork");
    let store = FileStore::open_readonly(overlay.path()).expect("read");
    let mut private = Database::open(
        FileStore::open(overlay.path()).expect("write"),
        Options::default(),
    )
    .expect("db");
    let lease = store.acquire_lease(1).expect("pin");
    let mut req = page(Request::literal("repeated"), 1);
    req.query.limit = 5000;
    req.workspace = 32 << 20;
    let mut seen = 0;
    for n in 0..3 {
        let result = search_partitions(&store, &req, |_, _| true, || false).expect("page");
        assert_eq!(result.result.total, 10_007);
        for hit in result.result.hits {
            assert_eq!(hit.id, format!("{seen:05}"));
            seen += 1;
        }
        req.cursor = result.next;
        if n == 0 {
            private
                .commit(
                    1,
                    Changes {
                        records: vec![],
                        delete: vec![Key {
                            namespace: "ns".into(),
                            id: "10001".into(),
                        }],
                    },
                )
                .expect("delete");
            private.collect(2, 1, true).expect("retain");
        }
    }
    assert_eq!(seen, 10_007);
    assert!(req.cursor.is_none());
    drop(lease);
    private.collect(2, 1, true).expect("collect");
    assert!(search_partitions(&store, &req, |_, _| true, || false).is_err());
    req.generation = 2;
    assert_eq!(
        search_partitions(&store, &req, |_, _| true, || false)
            .expect("current")
            .result
            .total,
        10_006
    );
}

#[test]
fn summary_wire_vector_and_inconsistent_mask() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().expect("dir");
    let files = || FileStore::open(dir.path()).expect("files");
    let mut db = Database::import(
        files(),
        Weights::default(),
        Options::default(),
        vec![Record::new("ns", "id", "abc")],
    )
    .expect("create");
    db.partition_summaries(1, true).expect("publish");
    drop(db);
    let path = dir.path().join("commit-2");
    let data = std::fs::read(&path).expect("read");
    let mut json: serde_json::Value = serde_json::from_slice(&data[32..]).expect("parse");
    let mask = json["summaries"]
        .as_object_mut()
        .expect("map")
        .values_mut()
        .next()
        .expect("slot");
    let mut expected = vec![0u64; 256];
    expected[148] = 1 << 38;
    assert_eq!(mask, &serde_json::json!(expected));
    mask[148] = serde_json::json!(0);
    let body = serde_json::to_vec(&json).expect("encode");
    std::fs::write(path, [Sha256::digest(&body).as_slice(), &body].concat()).expect("inject");
    assert!(matches!(
        Database::open(files(), Options::default()),
        Err(Error::Invalid)
    ));
}

#[test]
fn placed_search_verifies_replicas_and_preserves_pages() {
    use indicis::{Placement, ReplicaTransfer, search_placed, stage_replica, verify_snapshot};
    let source = tempfile::tempdir().expect("source");
    let a = tempfile::tempdir().expect("a");
    let b = tempfile::tempdir().expect("b");
    let mut db = Database::import(
        FileStore::open(source.path()).expect("store"),
        Weights::default(),
        Options::default(),
        records(),
    )
    .expect("import");
    db.partition_summaries(1, true).expect("page");
    let digest = verify_snapshot(source.path(), 2, || false)
        .expect("verify")
        .root_digest;
    let mut plan = ReplicaTransfer {
        generation: 2,
        digest: digest.clone(),
        partitions: (0..32).collect(),
        budget: 1,
    };
    let stage = |path: &std::path::Path, plan: &ReplicaTransfer| {
        stage_replica(source.path(), path, plan, || false)
    };
    assert!(matches!(stage(a.path(), &plan), Err(Error::Limit)));
    plan.budget = u64::MAX;
    let full = stage(a.path(), &plan).expect("full");
    plan.budget = full.copied_bytes - 1;
    assert!(matches!(stage(b.path(), &plan), Err(Error::Limit)));
    let root = format!("replica-{digest}");
    assert!(!b.path().join(&root).exists());
    let retry = stage(b.path(), &plan).expect("resume");
    assert!(retry.copied_bytes < full.copied_bytes);
    plan.budget = 0;
    assert_eq!(stage(b.path(), &plan).expect("reuse").copied_bytes, 0);
    plan.partitions.push(32);
    assert!(matches!(stage(a.path(), &plan), Err(Error::Invalid)));
    let paths = vec![a.path().to_owned(), b.path().to_owned()];
    let mut placement = Placement {
        digest,
        roots: paths.clone(),
        partitions: (0..32).map(|id| (id, paths.clone())).collect(),
    };
    assert!(
        placement
            .promote_replica(source.path(), b.path(), &plan, || false)
            .is_err()
    );
    assert_eq!(placement.roots, paths);
    plan.partitions = vec![0];
    placement
        .promote_replica(source.path(), b.path(), &plan, || false)
        .expect("promote");
    assert_eq!(placement.partitions[&0][0], b.path());
    assert_eq!(placement.partitions[&1], paths);
    placement
        .promote_replica(source.path(), a.path(), &plan, || false)
        .expect("restore");
    let mut q = Request::literal("needle");
    q.filter = indicis::Filter::Range("size".into(), 2, 23);
    q.limit = 20;
    let mut req = page(q, 2);
    let reader = FileStore::open_readonly(source.path()).expect("open");
    let first = search_partitions(&reader, &req, allow, || false).expect("source");
    req.cursor = first.next;
    let second = search_partitions(&reader, &req, allow, || false).expect("next");
    drop(reader);
    drop(db);
    source.close().expect("remove source");
    std::fs::write(a.path().join(&root), b"bad").expect("damage root");
    let block = FileStore::open_readonly(a.path())
        .expect("open")
        .list()
        .expect("files")
        .into_iter()
        .find(|n| n.starts_with("block-"))
        .expect("block");
    std::fs::write(a.path().join(&block), b"bad").expect("damage block");
    let got = search_placed(&placement, &req, allow, || false).expect("fallback");
    assert_eq!(got.failures, 2);
    assert_eq!(got.attempts, 67);
    assert_eq!(got.page.next, second.next);
    assert_eq!(
        serde_json::to_value(got.page.result).expect("page"),
        serde_json::to_value(second.result).expect("source")
    );
    placement.partitions.remove(&0);
    assert!(search_placed(&placement, &req, allow, || false).is_err());
    placement.partitions.insert(0, paths);
    std::fs::remove_file(b.path().join(&block)).expect("remove");
    assert!(search_placed(&placement, &req, allow, || false).is_err());
}
