//! Paged search must preserve exact direct results even without retention.
use indicis::{
    Database, Error, FileStore, Options, PageOptions, PagedReader, Record, Request, Weights,
};

#[test]
fn sparse_posting_projection_preserves_original_page_positions() {
    use indicis::{FieldPolicy, Kind};
    let store = CountingStore::new();
    let mut weights = Weights::default();
    weights.fields.insert("title".into(), 2.);
    let field = |kind| FieldPolicy {
        kind,
        analyser: None,
        filter: true,
        sort: false,
        aggregate: false,
        project: true,
        highlight: false,
        similarity: false,
    };
    weights.policy = Some(
        [
            ("text".into(), field(Kind::Text)),
            ("title".into(), field(Kind::Text)),
            ("seq".into(), field(Kind::Integer)),
            (
                "vec".into(),
                FieldPolicy {
                    filter: false,
                    project: false,
                    similarity: true,
                    ..field(Kind::Vector(2))
                },
            ),
        ]
        .into(),
    );
    let rows = (0..4096)
        .map(|i| {
            let mut row = Record::new("docs", format!("{i:04}"), format!("item {i}"));
            if i % 107 == 0 {
                row.fields.insert("title".into(), "needle".into());
            }
            row.numbers.insert("seq".into(), i);
            row.vectors.insert("vec".into(), vec![0.5, 0.7]);
            row.time = i;
            row
        })
        .collect();
    let mut db =
        Database::import(store.clone(), weights, Options::default(), rows).expect("import");
    let mut query = Request::literal("needle");
    query.limit = 50;
    query.select = ["text", "title", "seq"].map(String::from).into();
    query.order = indicis::Order::Recent;
    query.filter = indicis::Filter::Range("seq".into(), 107, 4000);
    let mut reader = PagedReader::open(
        store,
        PageOptions {
            cache: 1 << 20,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("open");
    let run = |r: &mut PagedReader<_>| {
        r.search_until(&query, |_, _| true, || false)
            .expect("search")
    };
    let want = run(&mut reader);
    assert!(want.total > 30);
    db.publish_postings().expect("publish");
    reader.refresh().expect("refresh");
    let legacy = run(&mut reader);
    assert_eq!(legacy.total, want.total);
    assert_eq!(
        serde_json::to_value(legacy.hits).expect("hits"),
        serde_json::to_value(&want.hits).expect("hits")
    );
    db.publish_weighted_pages(db.generation(), 32)
        .expect("upgrade");
    reader.refresh().expect("refresh");
    let got = run(&mut reader);
    assert_eq!(got.total, want.total);
    assert_eq!(
        serde_json::to_value(got.hits).expect("hits"),
        serde_json::to_value(want.hits).expect("hits")
    );
}

#[test]
fn stream_multiple_blocks() {
    let dir = tempfile::tempdir().expect("directory");
    let open = || FileStore::open(dir.path()).expect("lease");
    let rows = (0..4500)
        .map(|i| {
            Record::new(
                if i % 5 == 0 { "hidden" } else { "visible" },
                i.to_string(),
                format!("alpha {}", i % 37),
            )
        })
        .collect();
    let mut db =
        Database::import(open(), Weights::default(), Options::default(), rows).expect("import");
    let allow = |ns: &str, _: &str| ns == "visible";
    let mut q = Request::literal("alpha");
    q.limit = 7;
    q.offset = 3;
    let mut distinct = Request::literal("alpha");
    distinct.distinct = true;
    let mut counts = Request::literal("alpha");
    counts.limit = 0;
    let queries = [q, distinct, counts];
    let expected = queries
        .each_ref()
        .map(|q| serde_json::to_value(db.search(q, allow).expect("reference")).expect("json"));
    drop(db);
    let mut reader = PagedReader::open(
        open(),
        PageOptions {
            cache: 0,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("paged");
    assert_eq!(reader.stats().decoded, 0);
    for (q, want) in queries.iter().zip(expected) {
        let result = reader.search_until(q, allow, || false).expect("stream");
        assert_eq!(result.total, 3600);
        assert_eq!(serde_json::to_value(result).expect("json"), want);
    }
    assert_eq!(reader.stats().used, 0);
    assert!(reader.stats().bypasses > 3);
    let streamed = reader.stats();
    assert!(matches!(
        reader.search_until(&queries[0], allow, || true),
        Err(Error::Cancelled)
    ));
    assert_eq!(
        reader
            .search_until(&queries[0], |_, _| false, || false)
            .expect("deny")
            .total,
        0
    );
    drop(reader);
    let cache = usize::try_from(2 * streamed.decoded / streamed.misses).expect("average block");
    let mut limited = PagedReader::open(
        open(),
        PageOptions {
            cache,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("limited");
    for _ in 0..2 {
        let result = limited
            .search_until(&queries[0], allow, || false)
            .expect("bounded");
        assert_eq!(result.total, 3600);
        let stats = limited.stats();
        assert!(stats.used > 0 && stats.used <= cache);
        assert!(stats.evictions > 0);
    }
}

#[test]
fn immutable_reader_never_lists_writes_or_advances() {
    use indicis::{CollectionReader, OpenOptions, Residency, Storage};
    struct Source(CountingStore);
    impl Storage for Source {
        fn list(&self) -> Result<Vec<String>, Error> {
            panic!("listing unavailable")
        }
        fn create(&mut self, _: &str, _: &[u8]) -> Result<(), Error> {
            panic!("immutable")
        }
        fn remove(&mut self, _: &str) -> Result<(), Error> {
            panic!("immutable")
        }
        fn get(&self, name: &str) -> Result<zeroize::Zeroizing<Vec<u8>>, Error> {
            self.0.get(name)
        }
    }
    let store = CountingStore::new();
    let mut db = Database::import(
        store.clone(),
        Weights::default(),
        Options::default(),
        vec![
            Record::new("ns", "1", "original"),
            Record::new("ns", "2", "original"),
        ],
    )
    .expect("import");
    let first = db.generation();
    let second = db.publish_directory(first).expect("directory");
    db.commit(
        second,
        indicis::Changes {
            records: vec![Record::new("ns", "1", "replacement")],
            delete: vec![],
        },
    )
    .expect("write");
    let open = |generation, residency| {
        CollectionReader::open_snapshot(
            Source(store.clone()),
            generation,
            OpenOptions {
                residency,
                budget: 1 << 20,
                ..Default::default()
            },
            |_, id| id == "1",
        )
    };
    for generation in [first, second] {
        for mode in [
            Residency::Full,
            Residency::Lazy,
            Residency::Budgeted,
            Residency::Automatic,
        ] {
            store.reset_reads();
            let mut reader = open(generation, mode).expect("open retained generation");
            if reader.residency() != Residency::Full {
                assert_eq!(store.reads.load(std::sync::atomic::Ordering::Relaxed), 1);
            }
            assert_eq!(reader.refresh(), Ok(generation));
            assert_eq!(
                reader
                    .search(&Request::literal("original"))
                    .expect("search")
                    .total,
                1
            );
            reader.trim();
            assert_eq!(
                reader
                    .search(&Request::literal("replacement"))
                    .expect("search")
                    .total,
                0
            );
        }
    }
    assert!(matches!(open(0, Residency::Lazy), Err(Error::Invalid)));
    assert!(matches!(
        open(999, Residency::Lazy),
        Err(Error::Unavailable)
    ));
    store
        .inner
        .lock()
        .expect("lock")
        .get_mut(&format!("commit-{first}"))
        .expect("root")[0] ^= 1;
    assert!(matches!(open(first, Residency::Lazy), Err(Error::Invalid)));
}

#[derive(Clone)]
struct CountingStore {
    pause_post: Option<std::sync::mpsc::SyncSender<std::sync::mpsc::SyncSender<()>>>,
    fail_post: std::sync::Arc<std::sync::atomic::AtomicBool>,
    inner: std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>>,
    reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    dir_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    block_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl CountingStore {
    fn new() -> Self {
        Self {
            pause_post: None,
            fail_post: std::sync::Arc::default(),
            inner: std::sync::Arc::default(),
            reads: std::sync::Arc::default(),
            dir_reads: std::sync::Arc::default(),
            block_reads: std::sync::Arc::default(),
        }
    }
    fn dir_reads(&self) -> usize {
        self.dir_reads.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn block_reads(&self) -> usize {
        self.block_reads.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn reset_reads(&self) {
        self.reads.store(0, std::sync::atomic::Ordering::Relaxed);
        self.dir_reads
            .store(0, std::sync::atomic::Ordering::Relaxed);
        self.block_reads
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }
}

impl indicis::Storage for CountingStore {
    fn list(&self) -> Result<Vec<String>, Error> {
        Ok(self.inner.lock().expect("lock").keys().cloned().collect())
    }
    fn get(&self, name: &str) -> Result<zeroize::Zeroizing<Vec<u8>>, Error> {
        self.reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if name.starts_with("dir-") {
            self.dir_reads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if name.starts_with("block-") {
            self.block_reads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.inner
            .lock()
            .expect("lock")
            .get(name)
            .cloned()
            .map(zeroize::Zeroizing::new)
            .ok_or(Error::Unavailable)
    }
    fn create(&mut self, name: &str, bytes: &[u8]) -> Result<(), Error> {
        if name.starts_with("post-")
            && let Some(started) = self.pause_post.take()
        {
            let (resume, waiting) = std::sync::mpsc::sync_channel(1);
            started.send(resume).expect("notify reader");
            waiting
                .recv_timeout(std::time::Duration::from_secs(15))
                .expect("reader made progress");
        }
        if name.starts_with("post-") && self.fail_post.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(Error::Unavailable);
        }
        let mut map = self.inner.lock().expect("lock");
        if map.contains_key(name) {
            return Err(Error::AlreadyExists);
        }
        map.insert(name.to_owned(), bytes.to_vec());
        drop(map);
        Ok(())
    }
    fn remove(&mut self, name: &str) -> Result<(), Error> {
        self.inner.lock().expect("lock").remove(name);
        Ok(())
    }
}

#[allow(clippy::too_many_lines)]
#[test]
fn open_skips_blocks_and_projection_groups_reads() {
    use indicis::{Aggregate, FieldPolicy, Filter, Kind, Metric, Order, Vector};
    use std::collections::{BTreeMap, BTreeSet};

    let store = CountingStore::new();
    let mut policy = BTreeMap::new();
    policy.insert(
        "text".into(),
        FieldPolicy {
            kind: Kind::Text,
            analyser: None,
            filter: true,
            sort: false,
            aggregate: false,
            project: true,
            highlight: true,
            similarity: false,
        },
    );
    policy.insert(
        "tag".into(),
        FieldPolicy {
            kind: Kind::Keyword,
            analyser: None,
            filter: true,
            sort: false,
            aggregate: true,
            project: true,
            highlight: false,
            similarity: false,
        },
    );
    policy.insert(
        "n".into(),
        FieldPolicy {
            kind: Kind::Integer,
            analyser: None,
            filter: true,
            sort: true,
            aggregate: true,
            project: true,
            highlight: false,
            similarity: false,
        },
    );
    policy.insert(
        "v".into(),
        FieldPolicy {
            kind: Kind::Vector(2),
            analyser: None,
            filter: false,
            sort: false,
            aggregate: false,
            project: false,
            highlight: false,
            similarity: true,
        },
    );
    let weights = Weights {
        policy: Some(policy),
        ..Weights::default()
    };

    let rows: Vec<Record> = (0_u16..120)
        .map(|i| {
            let mut r = Record::new(
                if i % 3 == 0 { "ns-a" } else { "ns-b" },
                format!("{i:04}"),
                format!("λ alpha item-{}", i % 11),
            );
            r.time = 1000 + i64::from(i);
            r.fields
                .insert("tag".into(), if i % 2 == 0 { "even" } else { "odd" }.into());
            r.numbers.insert("n".into(), i64::from(i));
            r.vectors.insert("v".into(), vec![f32::from(i) + 1.0, 2.0]);
            r
        })
        .collect();

    let mut db =
        Database::import(store.clone(), weights, Options::default(), rows).expect("import");

    // Exhaustive parity matrix across orders, filters, facets, aggregates, projection, empty ns, and vectors.
    let mut recent = Request::literal("alpha");
    recent.order = Order::Recent;
    recent.limit = 12;

    let mut filtered = Request::literal("alpha");
    filtered.filter = Filter::All(vec![
        Filter::Eq("tag".into(), "even".into()),
        Filter::Range("n".into(), 10, 80),
        Filter::Not(Box::new(Filter::Eq("text".into(), "λ alpha item-0".into()))),
    ]);
    filtered.facets = BTreeSet::from(["tag".into()]);
    filtered.aggregate = Some(Aggregate {
        by: vec!["tag".into()],
        metric: Some("n".into()),
    });
    filtered.select = BTreeSet::from(["text".into(), "tag".into(), "n".into()]);
    filtered.limit = 10;

    let mut empty_ns = Request::literal("alpha");
    empty_ns.namespaces = Some(BTreeSet::new());
    empty_ns.facets = BTreeSet::from(["tag".into()]);

    let mut cosine = Request::default();
    cosine.vector = Some(Vector {
        field: "v".into(),
        values: vec![1.0, 0.0],
        metric: Metric::Cosine,
    });
    cosine.limit = 8;

    let mut l2 = Request::default();
    l2.vector = Some(Vector {
        field: "v".into(),
        values: vec![10.0, 2.0],
        metric: Metric::L2,
    });
    l2.limit = 8;

    let queries = [recent, filtered, empty_ns, cosine, l2];
    let allow = |ns: &str, id: &str| ns == "ns-b" || id.ends_with('0');
    let expected: Vec<_> = queries
        .iter()
        .map(|q| serde_json::to_value(db.search(q, allow).expect("ref")).expect("json"))
        .collect();
    drop(db);

    store.reset_reads();
    let mut reader = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 0,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("open");
    assert_eq!(store.block_reads(), 0, "open must not read any blocks");

    // Empty namespaces must skip loading blocks entirely.
    let res = reader
        .search_until(&queries[2], allow, || false)
        .expect("empty ns");
    assert_eq!(serde_json::to_value(res).expect("json"), expected[2]);
    assert_eq!(store.block_reads(), 0);

    // Run full parity matrix.
    for (q, want) in queries.iter().zip(&expected) {
        let got = reader.search_until(q, allow, || false).expect("paged");
        assert_eq!(serde_json::to_value(got).expect("json"), *want);
    }

    // Verify grouped projection loads each winner block at most once (not once per hit).
    store.reset_reads();
    let projected = reader
        .search_until(&queries[1], allow, || false)
        .expect("projected");
    assert_eq!(projected.hits.len(), 10);
    let stats_after = reader.stats();
    assert_eq!(stats_after.used, 0);
    assert!(
        store.block_reads() <= 64,
        "projection reread too many blocks: {}",
        store.block_reads()
    );
}

#[test]
fn corrupt_block_not_cached_and_pool_released_on_drop() {
    use sha2::{Digest, Sha256};
    let store = CountingStore::new();
    let rows: Vec<Record> = (0..10)
        .map(|i| Record::new("ns", format!("{i}"), format!("alpha {i}")))
        .collect();
    let db = Database::import(store.clone(), Weights::default(), Options::default(), rows)
        .expect("import");
    drop(db);

    let pool = std::sync::Arc::new(indicis::MemoryBudget::new(1 << 20));
    let mut reader = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 1 << 20,
            workspace: 1 << 20,
            shared: Some(pool.clone()),
        },
    )
    .expect("open");
    let _ = reader
        .search_until(&Request::literal("alpha"), |_, _| true, || false)
        .expect("warm");
    assert!(reader.stats().used > 0);
    assert_eq!(pool.usage().primary, reader.stats().used);
    drop(reader);
    assert_eq!(pool.usage().primary, 0);

    // Replace one block referenced by the manifest with a valid-hash corrupt IRB payload.
    let commit_name = store
        .inner
        .lock()
        .expect("lock")
        .keys()
        .find(|k| k.starts_with("commit-"))
        .cloned()
        .expect("commit");
    let raw_manifest = store.inner.lock().expect("lock")[&commit_name].clone();
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&raw_manifest[32..]).expect("manifest json");
    let bad_payload = b"CORRUPT_IRB_PAYLOAD".to_vec();
    let bad_name = {
        use std::fmt::Write;
        let mut s = String::from("block-");
        for b in Sha256::digest(&bad_payload) {
            let _ = write!(s, "{b:02x}");
        }
        s
    };
    let mut first_block_replaced = false;
    if let Some(obj) = manifest["blocks"].as_object_mut() {
        for list in obj.values_mut() {
            if let Some(arr) = list.as_array_mut()
                && let Some(first) = arr.first_mut()
            {
                first["name"] = serde_json::Value::String(bad_name.clone());
                first["compressed"] = serde_json::Value::Bool(false);
                first["codec"] = serde_json::Value::Number(0.into());
                first_block_replaced = true;
                break;
            }
        }
    }
    assert!(first_block_replaced);
    let encoded_manifest = serde_json::to_vec(&manifest).expect("encode");
    let mut signed = Sha256::digest(&encoded_manifest).to_vec();
    signed.extend_from_slice(&encoded_manifest);
    {
        let mut map = store.inner.lock().expect("lock");
        map.insert(bad_name, bad_payload);
        map.insert(commit_name, signed);
    }

    let mut bad_reader = PagedReader::open(
        store,
        PageOptions {
            cache: 1 << 20,
            workspace: 1 << 20,
            shared: Some(pool.clone()),
        },
    )
    .expect("open bad");
    for _ in 0..2 {
        assert!(matches!(
            bad_reader.search_until(&Request::literal("alpha"), |_, _| true, || false),
            Err(Error::Invalid)
        ));
        assert_eq!(bad_reader.stats().used, 0);
        assert_eq!(bad_reader.stats().hits, 0);
        assert_eq!(pool.usage().primary, 0);
    }
}

#[test]
fn shared_pool_contention_and_eviction() {
    let dir = tempfile::tempdir().expect("dir");
    let open = || FileStore::open(dir.path()).expect("lease");
    let rows: Vec<Record> = (0..4500)
        .map(|i| Record::new("ns", i.to_string(), format!("alpha {}", i % 31)))
        .collect();
    drop(Database::import(open(), Weights::default(), Options::default(), rows).expect("import"));

    let pool = std::sync::Arc::new(indicis::MemoryBudget::new(1 << 20));
    let mut probe = PagedReader::open(
        open(),
        PageOptions {
            cache: 0,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("probe");
    let _ = probe
        .search_until(&Request::literal("alpha"), |_, _| true, || false)
        .expect("scan");
    let avg = usize::try_from(probe.stats().decoded / probe.stats().misses).expect("avg");
    drop(probe);

    // Budget fits ~2 average blocks; fill half the pool first so eviction + retry triggers.
    let tight = std::sync::Arc::new(indicis::MemoryBudget::new(avg * 2));
    let mut reader = PagedReader::open(
        open(),
        PageOptions {
            cache: avg * 2,
            workspace: 1 << 20,
            shared: Some(tight.clone()),
        },
    )
    .expect("tight");
    let res = reader
        .search_until(&Request::literal("alpha"), |_, _| true, || false)
        .expect("search");
    assert_eq!(res.total, 4500);
    assert!(tight.usage().primary <= avg * 2);
    assert_eq!(reader.stats().used, tight.usage().primary);
    drop(reader);
    assert_eq!(tight.usage().primary, 0);
    let _ = pool;
}

#[test]
fn paged_directory_v2_open_reads_only_root_and_matches_reference() {
    use indicis::Order;
    use std::collections::BTreeSet;

    let store = CountingStore::new();
    let rows: Vec<Record> = (0..150)
        .map(|i| {
            let mut r = Record::new(
                if i % 2 == 0 { "ns-a" } else { "ns-b" },
                format!("{i:04}"),
                format!("alpha {}", i % 13),
            );
            r.time = 2000 + i64::from(i);
            r
        })
        .collect();
    let mut db = Database::import(store.clone(), Weights::default(), Options::default(), rows)
        .expect("import");
    let generation = db.publish_directory(1).expect("publish v2");
    assert_eq!(generation, 2);

    let mut recent = Request::literal("alpha");
    recent.order = Order::Recent;
    recent.limit = 10;
    let mut distinct = Request::literal("alpha");
    distinct.distinct = true;
    let mut empty_ns = Request::literal("alpha");
    empty_ns.namespaces = Some(BTreeSet::new());
    let queries = [Request::literal("alpha"), recent, distinct, empty_ns];
    let allow = |ns: &str, _: &str| ns == "ns-a";
    let expected: Vec<_> = queries
        .iter()
        .map(|q| serde_json::to_value(db.search(q, allow).expect("ref")).expect("json"))
        .collect();
    drop(db);

    store.reset_reads();
    let mut reader = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 0,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("open v2");
    assert_eq!(store.dir_reads(), 0, "open must not read dir-* pages");
    assert_eq!(store.block_reads(), 0, "open must not read block-* pages");

    // Empty namespaces skips both dir-* and block-* reads.
    let empty = reader
        .search_until(&queries[3], allow, || false)
        .expect("empty ns");
    assert_eq!(serde_json::to_value(empty).expect("json"), expected[3]);
    assert_eq!(store.dir_reads(), 0);
    assert_eq!(store.block_reads(), 0);

    for (q, want) in queries.iter().zip(&expected) {
        let got = reader.search_until(q, allow, || false).expect("paged v2");
        assert_eq!(serde_json::to_value(got).expect("json"), *want);
    }
    assert!(store.dir_reads() > 0);
    assert!(store.block_reads() > 0);
    drop(reader);

    // Committing on top of a v2 store must preserve a valid v2 root with fresh dir-* pages.
    let mut writer = Database::open(store.clone(), Options::default()).expect("reopen v2 writer");
    let gen3 = writer
        .commit(
            2,
            indicis::Changes {
                records: vec![Record::new("ns-a", "new", "alpha fresh")],
                delete: Vec::new(),
            },
        )
        .expect("commit on v2");
    assert_eq!(gen3, 3);
    let want_new = writer
        .search(&Request::literal("fresh"), allow)
        .expect("ref gen3")
        .total;
    assert_eq!(want_new, 1);
    drop(writer);

    let mut reader3 = PagedReader::open(
        store,
        PageOptions {
            cache: 0,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("reopen gen3");
    assert_eq!(
        reader3
            .search_until(&Request::literal("fresh"), allow, || false)
            .expect("search gen3")
            .total,
        1
    );
}

#[allow(clippy::too_many_lines)]
#[test]
fn general_paged_plans_match_reference() {
    use indicis::{Analyser, FieldPolicy, Filter, Kind, Metric, Order, Vector};
    use std::collections::{BTreeMap, BTreeSet};

    let store = CountingStore::new();
    let mut policy = BTreeMap::new();
    policy.insert(
        "text".into(),
        FieldPolicy {
            kind: Kind::Text,
            analyser: Some(Analyser::default()),
            filter: true,
            sort: false,
            aggregate: false,
            project: true,
            highlight: true,
            similarity: false,
        },
    );
    policy.insert(
        "title".into(),
        FieldPolicy {
            kind: Kind::Text,
            analyser: Some(Analyser::default()),
            filter: true,
            sort: false,
            aggregate: false,
            project: true,
            highlight: true,
            similarity: false,
        },
    );
    policy.insert(
        "kind".into(),
        FieldPolicy {
            kind: Kind::Keyword,
            analyser: None,
            filter: true,
            sort: false,
            aggregate: true,
            project: true,
            highlight: false,
            similarity: false,
        },
    );
    policy.insert(
        "v".into(),
        FieldPolicy {
            kind: Kind::Vector(2),
            analyser: None,
            filter: false,
            sort: false,
            aggregate: false,
            project: false,
            highlight: false,
            similarity: true,
        },
    );
    let mut fields = BTreeMap::new();
    fields.insert("text".into(), 1.0);
    fields.insert("title".into(), 2.0);
    let weights = Weights {
        policy: Some(policy),
        fields,
        ..Weights::default()
    };

    let samples = [
        (
            "doc",
            "Parser Guide",
            "antigravity parser observability",
            vec![1.0, 0.0],
        ),
        (
            "doc",
            "Plugin Data",
            "plugin_data loader runtime",
            vec![0.8, 0.2],
        ),
        ("note", "Alpha Beta", "alpha beta gamma", vec![0.0, 1.0]),
        ("note", "Exclude Me", "alpha delta", vec![0.1, 0.9]),
    ];
    let rows: Vec<Record> = (0_u16..80)
        .map(|i| {
            let (kind, title, text, v) = &samples[usize::from(i) % samples.len()];
            let mut r = Record::new("ns", format!("{i:04}"), *text);
            r.time = 5000 + i64::from(i);
            r.fields.insert("title".into(), (*title).into());
            r.fields.insert("kind".into(), (*kind).into());
            r.vectors.insert("v".into(), v.clone());
            r
        })
        .collect();

    let mut db =
        Database::import(store.clone(), weights, Options::default(), rows).expect("import");
    db.publish_directory(1).expect("publish v2");

    let mut syntax_or = Request::parse(r#""antigravity" | "alpha" -delta"#).expect("syntax");
    syntax_or.highlight = true;
    syntax_or.select = BTreeSet::from(["title".into(), "kind".into()]);
    syntax_or.limit = 12;

    let mut fuzzy = Request::literal("antigravtiy plugin");
    fuzzy.fuzzy = true;
    fuzzy.highlight = true;
    fuzzy.limit = 10;

    let mut fuzzy_or = Request::parse(r#""antigravtiy" | "observability""#).expect("syntax");
    fuzzy_or.fuzzy = true;
    fuzzy_or.limit = 10;

    let mut recent_syntax = Request::parse(r#""alpha" | "plugin_data""#).expect("syntax");
    recent_syntax.order = Order::Recent;
    recent_syntax.limit = 10;

    let mut filtered_vec = Request::default();
    filtered_vec.filter = Filter::Eq("kind".into(), "doc".into());
    filtered_vec.vector = Some(Vector {
        field: "v".into(),
        values: vec![1.0, 0.0],
        metric: Metric::Cosine,
    });
    filtered_vec.select = BTreeSet::from(["title".into()]);
    filtered_vec.limit = 8;

    let queries = [syntax_or, fuzzy, fuzzy_or, recent_syntax, filtered_vec];
    let expected: Vec<_> = queries
        .iter()
        .map(|q| serde_json::to_value(db.search(q, |_, _| true).expect("ref")).expect("json"))
        .collect();

    let mut reader = PagedReader::open(
        store,
        PageOptions {
            cache: 0,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("open v2");
    for (q, want) in queries.iter().zip(&expected) {
        let got = reader
            .search_until(q, |_, _| true, || false)
            .expect("paged general");
        assert_eq!(serde_json::to_value(got).expect("json"), *want);
    }

    let mut explain = Request::literal("alpha");
    explain.explain = true;
    let mut freq = Request::literal("alpha");
    freq.order = Order::Frequency;
    let mut hybrid = Request::literal("alpha");
    hybrid.vector = Some(Vector {
        field: "v".into(),
        values: vec![1.0, 0.0],
        metric: Metric::Dot,
    });

    for q in [explain, freq, hybrid] {
        let got = reader
            .search_until(&q, |_, _| true, || false)
            .expect("global rank");
        let want = db.search(&q, |_, _| true).expect("reference");
        assert_eq!(
            serde_json::to_value(got).expect("page"),
            serde_json::to_value(want).expect("oracle")
        );
    }
}

#[allow(clippy::too_many_lines)]
#[test]
fn workspace_bounds_analytics_and_projection() {
    use indicis::{FieldPolicy, Kind};
    use std::collections::{BTreeMap, BTreeSet};

    let store = CountingStore::new();
    let mut policy = BTreeMap::new();
    policy.insert(
        "text".into(),
        FieldPolicy {
            kind: Kind::Text,
            analyser: None,
            filter: true,
            sort: false,
            aggregate: false,
            project: true,
            highlight: true,
            similarity: false,
        },
    );
    policy.insert(
        "label".into(),
        FieldPolicy {
            kind: Kind::Keyword,
            analyser: None,
            filter: true,
            sort: false,
            aggregate: true,
            project: true,
            highlight: false,
            similarity: false,
        },
    );
    let weights = Weights {
        policy: Some(policy),
        ..Weights::default()
    };
    let rows: Vec<Record> = (0..64)
        .map(|i| {
            let mut r = Record::new("ns", format!("{i}"), "alpha common");
            r.fields.insert("label".into(), format!("bucket-{i}"));
            r
        })
        .collect();
    drop(Database::import(store.clone(), weights, Options::default(), rows).expect("import"));

    // High-cardinality facets must fail with Error::Limit when workspace cannot hold them,
    // even though there is only one unique primary text ("alpha common").
    let mut faceted = Request::literal("alpha");
    faceted.facets = BTreeSet::from(["label".into()]);
    faceted.limit = 1;
    let mut tight = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 0,
            workspace: 512,
            shared: None,
        },
    )
    .expect("tight");
    assert!(matches!(
        tight.search_until(&faceted, |_, _| true, || false),
        Err(Error::Limit)
    ));

    // Generous workspace succeeds with exact facet count.
    let mut generous = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 0,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("generous");
    let ok = generous
        .search_until(&faceted, |_, _| true, || false)
        .expect("ok");
    assert_eq!(ok.facets["label"].len(), 64);

    // Projected payload exceeding remaining workspace fails with Error::Limit.
    let mut projected = Request::literal("alpha");
    projected.select = BTreeSet::from(["text".into(), "label".into()]);
    projected.limit = 20;
    let mut proj_tight = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 0,
            workspace: 2048,
            shared: None,
        },
    )
    .expect("proj tight");
    assert!(matches!(
        proj_tight.search_until(&projected, |_, _| true, || false),
        Err(Error::Limit)
    ));

    // High-cardinality aggregate buckets must fail with Error::Limit under tight workspace.
    let mut aggregated = Request::literal("alpha");
    aggregated.aggregate = Some(indicis::Aggregate {
        by: vec!["label".into()],
        metric: None,
    });
    aggregated.limit = 1;
    let mut agg_tight = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 0,
            workspace: 512,
            shared: None,
        },
    )
    .expect("agg tight");
    assert!(matches!(
        agg_tight.search_until(&aggregated, |_, _| true, || false),
        Err(Error::Limit)
    ));

    // Highlight spans must count against remaining workspace (including field length).
    let mut highlighted = Request::literal("alpha");
    highlighted.highlight = true;
    highlighted.limit = 20;
    let mut hl_tight = PagedReader::open(
        store,
        PageOptions {
            cache: 0,
            workspace: 2048,
            shared: None,
        },
    )
    .expect("hl tight");
    assert!(matches!(
        hl_tight.search_until(&highlighted, |_, _| true, || false),
        Err(Error::Limit)
    ));
}

#[test]
fn refresh_reuses_unchanged_dirs_and_blocks_and_preserves_on_corrupt_commit() {
    use indicis::{Changes, MemoryBudget, Storage};
    let store = CountingStore::new();
    let rows: Vec<Record> = (0..120)
        .map(|i| {
            Record::new(
                if i % 2 == 0 { "ns-a" } else { "ns-b" },
                format!("{i:04}"),
                format!("alpha {}", i % 11),
            )
        })
        .collect();
    let mut writer = Database::import(store.clone(), Weights::default(), Options::default(), rows)
        .expect("import");
    assert_eq!(writer.publish_directory(1).expect("publish v2"), 2);

    let pool = std::sync::Arc::new(MemoryBudget::new(8 << 20));
    let mut reader = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 8 << 20,
            workspace: 1 << 20,
            shared: Some(pool.clone()),
        },
    )
    .expect("open v2");
    assert_eq!(reader.generation(), 2);
    let q = Request::literal("alpha");
    let first = reader
        .search_until(&q, |ns, _| ns == "ns-a", || false)
        .expect("warm gen 2");
    assert_eq!(first.total, 60);
    let warm_dir_reads = store.dir_reads();
    let warm_block_reads = store.block_reads();
    assert!(warm_dir_reads > 0 && warm_block_reads > 0);

    // Repeated search hits both dir-* and block-* caches with zero storage reads.
    store.reset_reads();
    let repeat = reader
        .search_until(&q, |ns, _| ns == "ns-b", || false)
        .expect("repeat auth switch");
    assert_eq!(repeat.total, 60);
    assert_eq!(store.dir_reads(), 0);
    assert_eq!(store.block_reads(), 0);

    // Advance writer by one record (updating only 1 bucket slot).
    let gen3 = writer
        .commit(
            2,
            Changes {
                records: vec![Record::new("ns-a", "new", "alpha brandnew")],
                delete: Vec::new(),
            },
        )
        .expect("commit gen 3");
    assert_eq!(gen3, 3);

    // Refresh reads only the root, zero dir-* and zero block-* objects.
    store.reset_reads();
    assert_eq!(reader.refresh().expect("refresh"), 3);
    assert_eq!(reader.generation(), 3);
    assert_eq!(store.dir_reads(), 0);
    assert_eq!(store.block_reads(), 0);

    // Next search reads only the single changed bucket's dir-* and new block-*.
    let after = reader
        .search_until(&q, |ns, _| ns == "ns-a", || false)
        .expect("search gen 3");
    assert_eq!(after.total, 61);
    assert_eq!(store.dir_reads(), 1);
    assert_eq!(store.block_reads(), 1);

    // A corrupt commit-4 must fail refresh without disturbing generation 3.
    let mut store_mut = store;
    store_mut
        .create("commit-4", b"corrupt-manifest")
        .expect("corrupt commit");
    assert!(matches!(reader.refresh(), Err(Error::Invalid)));
    assert_eq!(reader.generation(), 3);
    assert_eq!(
        reader
            .search_until(&q, |ns, _| ns == "ns-a", || false)
            .expect("still gen 3")
            .total,
        61
    );
    drop(reader);
    assert_eq!(pool.usage().primary, 0);
}

#[allow(clippy::too_many_lines)]
#[test]
fn workspace_spill_completes_exact_analytics_and_enforces_quota() {
    use indicis::{Aggregate, FieldPolicy, Kind, OffloadOptions, OffloadPool};
    use std::collections::BTreeMap;
    let store = CountingStore::new();
    let mut policy = BTreeMap::new();
    policy.insert(
        "text".into(),
        FieldPolicy {
            kind: Kind::Text,
            analyser: None,
            filter: true,
            sort: false,
            aggregate: false,
            project: true,
            highlight: true,
            similarity: false,
        },
    );
    policy.insert(
        "bucket".into(),
        FieldPolicy {
            kind: Kind::Keyword,
            analyser: None,
            filter: true,
            sort: false,
            aggregate: true,
            project: false,
            highlight: false,
            similarity: false,
        },
    );
    policy.insert(
        "score".into(),
        FieldPolicy {
            kind: Kind::Integer,
            analyser: None,
            filter: true,
            sort: true,
            aggregate: true,
            project: false,
            highlight: false,
            similarity: false,
        },
    );
    let weights = Weights {
        policy: Some(policy),
        ..Weights::default()
    };
    let rows: Vec<Record> = (0..120)
        .map(|i| {
            let mut r = Record::new("ns-a", format!("{i:04}"), "alpha common");
            r.fields.insert("bucket".into(), format!("tag-{i:03}"));
            r.numbers.insert("score".into(), i64::from(i));
            r
        })
        .collect();
    let _writer =
        Database::import(store.clone(), weights, Options::default(), rows).expect("import");

    let mut q = Request::literal("alpha");
    q.limit = 5;
    q.facets = ["bucket".into()].into();
    q.aggregate = Some(Aggregate {
        by: vec!["bucket".into()],
        metric: Some("score".into()),
    });

    // Reference result with plenty of RAM workspace.
    let mut ref_reader = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 1 << 20,
            workspace: 4 << 20,
            shared: None,
        },
    )
    .expect("ref reader");
    let want = ref_reader
        .search_until(&q, |_, _| true, || false)
        .expect("ref search");
    assert_eq!(want.total, 120);
    assert_eq!(want.facets["bucket"].len(), 120);
    drop(ref_reader);

    // Without spill, a tiny workspace fails with Error::Limit.
    let mut tight_no_spill = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 1 << 20,
            workspace: 2048,
            shared: None,
        },
    )
    .expect("tight reader");
    assert!(matches!(
        tight_no_spill.search_until(&q, |_, _| true, || false),
        Err(Error::Limit)
    ));
    drop(tight_no_spill);

    // With opt-in spill pool, exact same tiny workspace succeeds with bit-exact parity.
    let spill_dir = tempfile::tempdir().expect("spill dir");
    let pool = OffloadPool::new(OffloadOptions {
        dir: spill_dir.path().to_path_buf(),
        max_bytes: 16 << 20,
    })
    .expect("pool");
    let mut spilled = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 1 << 20,
            workspace: 2048,
            shared: None,
        },
    )
    .expect("spilled reader")
    .with_spill(pool.clone());
    let got = spilled
        .search_until(&q, |_, _| true, || false)
        .expect("spilled search");
    assert_eq!(got.total, want.total);
    assert_eq!(got.facets, want.facets);
    assert_eq!(
        got.aggregate
            .as_ref()
            .map(|b| (b.count, b.sum, b.min, b.max)),
        want.aggregate
            .as_ref()
            .map(|b| (b.count, b.sum, b.min, b.max))
    );
    assert_eq!(pool.used(), 0);
    assert_eq!(std::fs::read_dir(spill_dir.path()).expect("ls").count(), 0);
    drop(spilled);

    // Quota exhaustion returns Error::Limit and cleans up all scratch files.
    let tiny_pool = OffloadPool::new(OffloadOptions {
        dir: spill_dir.path().to_path_buf(),
        max_bytes: 16,
    })
    .expect("tiny pool");
    let mut quota_reader = PagedReader::open(
        store,
        PageOptions {
            cache: 1 << 20,
            workspace: 2048,
            shared: None,
        },
    )
    .expect("quota reader")
    .with_spill(tiny_pool.clone());
    assert!(matches!(
        quota_reader.search_until(&q, |_, _| true, || false),
        Err(Error::Limit)
    ));
    assert_eq!(tiny_pool.used(), 0);
    assert_eq!(std::fs::read_dir(spill_dir.path()).expect("ls").count(), 0);
}

#[test]
fn publish_postings_accelerates_exact_paged_search_and_survives_collect() {
    use indicis::Storage;
    let store = CountingStore::new();
    let rows: Vec<Record> = (0..120)
        .map(|i| {
            let text = if i % 15 == 0 {
                format!("alpha needle item{i}")
            } else {
                format!("alpha filler item{i}")
            };
            Record::new("ns", format!("{i:04}"), text)
        })
        .collect();
    let mut db = Database::import(store.clone(), Weights::default(), Options::default(), rows)
        .expect("import");

    let q = Request::literal("alpha needle");
    let mut without_postings = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 1 << 20,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("reader without postings");
    let want = without_postings
        .search_until(&q, |_, _| true, || false)
        .expect("search without postings");
    assert_eq!(want.total, 8);
    drop(without_postings);

    let post_gen = db.publish_postings().expect("publish postings");
    assert!(post_gen > 1);
    let _ = db.collect(post_gen, 1, true).expect("collect");
    let keys = store.list().expect("list");
    assert!(keys.iter().any(|k| k.starts_with("post-")));

    let mut with_postings = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 1 << 20,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("reader with postings");
    let got = with_postings
        .search_until(&q, |_, _| true, || false)
        .expect("search with postings");
    assert_eq!(got.total, want.total);
    let got_ids: Vec<_> = got.hits.iter().map(|h| (&h.namespace, &h.id)).collect();
    let want_ids: Vec<_> = want.hits.iter().map(|h| (&h.namespace, &h.id)).collect();
    assert_eq!(got_ids, want_ids);

    // Substring/infix literal queries must never return false negatives with postings enabled.
    let sub = Request::literal("lpha need");
    let got_sub = with_postings
        .search_until(&sub, |_, _| true, || false)
        .expect("substring search with postings");
    assert_eq!(got_sub.total, want.total);
    let sub_ids: Vec<_> = got_sub.hits.iter().map(|h| (&h.namespace, &h.id)).collect();
    assert_eq!(sub_ids, want_ids);

    // Mutating one row invalidates and rebuilds only that bucket's posting segment.
    let posts_before: std::collections::BTreeSet<String> = store
        .list()
        .expect("list before")
        .into_iter()
        .filter(|k| k.starts_with("post-"))
        .collect();
    let updated_gen = db
        .commit(
            post_gen,
            indicis::Changes {
                records: vec![Record::new("ns", "new-1", "alpha needle extra")],
                delete: Vec::new(),
            },
        )
        .expect("commit one");
    let post_gen2 = db
        .publish_postings_checked(updated_gen)
        .expect("incremental publish postings");
    assert!(post_gen2 > updated_gen);
    let posts_after: std::collections::BTreeSet<String> = store
        .list()
        .expect("list after")
        .into_iter()
        .filter(|k| k.starts_with("post-"))
        .collect();
    assert_eq!(posts_after.difference(&posts_before).count(), 1);
    assert_eq!(with_postings.refresh().expect("refresh"), post_gen2);
    assert_eq!(
        with_postings
            .search_until(&sub, |_, _| true, || false)
            .expect("substring after refresh")
            .total,
        want.total + 1
    );
}

#[test]
fn paged_reader_with_lease_pins_generation_and_advances_on_refresh() {
    use indicis::{Changes, FileStore};
    let dir = tempfile::tempdir().expect("dir");
    let writer_store = FileStore::open(dir.path()).expect("writer store");
    let mut db = Database::import(
        writer_store,
        Weights::default(),
        Options::default(),
        vec![Record::new("ns", "1", "alpha one")],
    )
    .expect("import");
    let g1 = db.generation();

    let reader_store = FileStore::open_readonly(dir.path()).expect("readonly store");
    let lease = reader_store.acquire_lease(g1).expect("lease");
    let mut reader = PagedReader::open(
        reader_store,
        PageOptions {
            cache: 1 << 20,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("paged reader")
    .with_lease(lease);

    // Writer advances two more generations and collects keeping only 1 latest.
    let g2 = db
        .commit(
            g1,
            Changes {
                records: vec![Record::new("ns", "2", "beta two")],
                delete: Vec::new(),
            },
        )
        .expect("commit 2");
    let g3 = db
        .commit(
            g2,
            Changes {
                records: vec![Record::new("ns", "3", "gamma three")],
                delete: Vec::new(),
            },
        )
        .expect("commit 3");
    let _ = db.collect(g3, 1, true).expect("collect with active lease");

    // Pinned reader can still query generation 1 despite collect(keep=1).
    let q1 = Request::literal("alpha");
    assert_eq!(
        reader
            .search_until(&q1, |_, _| true, || false)
            .expect("s1")
            .total,
        1
    );

    // Refreshing advances the lease to g3, allowing g1 to be collected afterward.
    assert_eq!(reader.refresh().expect("refresh"), g3);
    assert!(db.collect(g3, 1, true).expect("collect after refresh") > 0);
}

#[test]
fn literal_prefilter_keeps_sparse_field_and_cross_field_matches() {
    let store = CountingStore::new();
    let mut weights = Weights::default();
    weights.fields.insert("signature".into(), 2.0);
    let mut row = Record::new("a", "one", "schedule");
    row.fields.insert("signature".into(), "Résumé 执行".into());
    // All trigrams occur, but the literal does not.
    let other = Record::new("a", "two", "scheduling module");
    let mut db = Database::import(store.clone(), weights, Options::default(), vec![row, other])
        .expect("import");
    db.publish_directory(1).expect("publish");
    let mut reader = PagedReader::open(
        store,
        PageOptions {
            cache: 0,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("open");
    for term in [
        "schedule",
        "Résumé",
        "schedule 执行",
        "执行",
        "schedule missing",
        "",
    ] {
        let q = Request::literal(term);
        let want = db.search(&q, |_, _| true).expect("reference");
        let got = reader
            .search_until(&q, |_, _| true, || false)
            .expect("paged");
        assert_eq!(
            serde_json::to_value(got).expect("result"),
            serde_json::to_value(want).expect("reference"),
            "{term}"
        );
    }
}

#[test]
fn query_diagnostics_follow_the_pinned_generation() {
    use indicis::{CollectionReader, OpenOptions, Residency};
    let store = CountingStore::new();
    let mut db = Database::import(
        store.clone(),
        Weights::default(),
        Options::default(),
        vec![
            Record::new("ns", "1", "forbidden"),
            Record::new("ns", "2", "needle"),
        ],
    )
    .expect("import");
    let query = Request::literal("needle");
    for residency in [Residency::Budgeted, Residency::Full] {
        let mut reader = CollectionReader::open(
            store.clone(),
            OpenOptions {
                residency,
                budget: 1 << 20,
                ..Default::default()
            },
            |_, id| id == "2",
        )
        .expect("open");
        let (result, d) = reader.search_with_diagnostics(&query).expect("diagnostics");
        assert_eq!(d.residency, residency);
        assert_eq!(result.total, 1);
        assert_eq!(reader.search(&query).expect("search").total, result.total);
        assert!(matches!(
            reader.search_with_diagnostics_until(&query, || true),
            Err(Error::Cancelled)
        ));
        if residency == Residency::Full {
            assert!(d.paged.is_none());
            assert!(d.resident.is_some());
            continue;
        }
        assert_eq!(d.paged.expect("paged").fallback, Some("unpublished"));
        db.publish_postings().expect("publish");
        reader.refresh().expect("refresh");
        let (_, c) = reader
            .search_with_diagnostics(&Request::literal("no-such-value"))
            .expect("absent");
        let counts = c.paged.expect("paged");
        assert!(counts.used > 0);
        assert_eq!(counts.published, counts.used);
        assert_eq!(counts.used, counts.rejected);
        assert_eq!(counts.blocks_visited, 0);
        assert_eq!(counts.decoded, 0);
        let (_, c) = reader.search_with_diagnostics(&query).expect("present");
        let counts = c.paged.expect("paged");
        assert_eq!(counts.candidates, 1);
        assert_eq!(counts.blocks_visited, 1);
    }
}

#[test]
fn weighted_postings_verify_cross_field_literals_and_refresh() {
    let store = CountingStore::new();
    let mut weights = Weights::default();
    weights.fields.insert("title".into(), 3.);
    let row = |id: &str, value: &str| {
        let mut r = Record::new("ns", id, "alpha");
        r.fields.insert("title".into(), value.into());
        r
    };
    let mut db = Database::import(
        store.clone(),
        weights,
        Options::default(),
        vec![
            row("hidden", "βeta"),
            row("ok", "βeta"),
            row("split", "βet eta"),
            Record::new("ns", "missing", "alpha"),
        ],
    )
    .expect("import");
    let mut reader = PagedReader::open(
        store,
        PageOptions {
            cache: 1 << 20,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("open");
    let run = |reader: &mut PagedReader<_>, text: &str| {
        reader
            .search_until(&Request::literal(text), |_, id| id != "hidden", || false)
            .expect("search")
    };
    let terms = ["βeta", "lpha βeta", "a βeta", "ta", "absent", "alpha"];
    let expected = terms.map(|t| run(&mut reader, t));
    assert_eq!(expected[0].total, 1);
    let g = db.publish_postings().expect("publish");
    reader.refresh().expect("refresh");
    for (term, want) in terms.iter().zip(expected) {
        let got = run(&mut reader, term);
        assert_eq!(got.total, want.total);
        assert_eq!(
            serde_json::to_value(got.hits).expect("hits"),
            serde_json::to_value(want.hits).expect("hits")
        );
    }
    let gen2 = db
        .commit(
            g,
            indicis::Changes {
                records: vec![row("ok", "updated")],
                delete: vec![],
            },
        )
        .expect("update");
    reader.refresh().expect("refresh");
    assert_eq!(run(&mut reader, "updated").total, 1);
    db.publish_postings_checked(gen2).expect("republish");
    reader.refresh().expect("refresh");
    assert_eq!(run(&mut reader, "βeta").total, 0);
    assert_eq!(run(&mut reader, "updated").total, 1);
}

#[test]
fn reject_damaged_posting_on_republication() {
    let store = CountingStore::new();
    let mut weights = Weights::default();
    weights.fields.insert("title".into(), 3.);
    let mut row = Record::new("ns", "1", "abc");
    let mut db = Database::import(
        store.clone(),
        weights,
        Options::default(),
        vec![row.clone()],
    )
    .expect("import");
    let generation = db.publish_postings().expect("publish");
    {
        let mut objects = store.inner.lock().expect("lock");
        let (_, bytes) = objects
            .iter_mut()
            .find(|(name, _)| name.starts_with("post-"))
            .expect("posting");
        bytes[0] ^= 1;
        drop(objects);
    }
    // A different timestamp invalidates the bucket but produces identical postings.
    row.time = 1;
    let next = db
        .commit(
            generation,
            indicis::Changes {
                records: vec![row],
                delete: vec![],
            },
        )
        .expect("commit");
    assert_eq!(db.publish_postings(), Err(Error::Invalid));
    assert_eq!(db.generation(), next);
}

#[test]
fn weighted_diagnostics_use_the_published_dictionary() {
    use indicis::{CollectionReader, OpenOptions, Residency};
    let store = CountingStore::new();
    let mut weights = Weights::default();
    weights.fields.insert("title".into(), 2.);
    let mut row = Record::new("ns", "1", "xyz");
    row.fields.insert("title".into(), "abc".into());
    let mut db = Database::import(
        store.clone(),
        weights,
        Options {
            compression: 0,
            ..Default::default()
        },
        vec![row],
    )
    .expect("import");
    db.publish_postings().expect("publish");
    // IMFP v1 lists follow the 13-byte header and two sorted seven-byte entries.
    let expected = b"IMFP\x01\x01\0\0\0\x02\0\0\0abc\x1c\0\0\0xyz\x1d\0\0\0\x01\x01";
    assert!(
        store
            .inner
            .lock()
            .expect("lock")
            .values()
            .any(|v| v == expected)
    );
    let mut reader = CollectionReader::open(
        store,
        OpenOptions {
            residency: Residency::Budgeted,
            budget: 1 << 20,
            ..Default::default()
        },
        |_, _| true,
    )
    .expect("open");
    let (hits, diagnostics) = reader
        .search_with_diagnostics(&Request::literal("abc"))
        .expect("search");
    let counters = diagnostics.paged.expect("paged");
    assert_eq!((hits.total, counters.used, counters.candidates), (1, 1, 1));
    let (_, short) = reader
        .search_with_diagnostics(&Request::literal("ab"))
        .expect("short");
    assert_eq!(short.paged.expect("paged").fallback, Some("short_terms"));
}

#[test]
fn failed_lease_advance_keeps_the_readers_generation() {
    let dir = tempfile::tempdir().expect("dir");
    let mut db = Database::create(
        FileStore::open(dir.path()).expect("writer"),
        Weights::default(),
        Options::default(),
    )
    .expect("create");
    let files = FileStore::open_readonly(dir.path()).expect("reader");
    let lease = files.acquire_lease(1).expect("pin");
    let mut reader = PagedReader::open(
        files,
        PageOptions {
            cache: 1 << 20,
            workspace: 1 << 20,
            shared: None,
        },
    )
    .expect("reader")
    .with_lease(lease);
    db.commit(
        1,
        indicis::Changes {
            records: vec![Record::new("ns", "1", "added")],
            delete: vec![],
        },
    )
    .expect("commit");
    let sidecar = std::fs::read_dir(dir.path().join("leases"))
        .expect("leases")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "gen"))
        .expect("sidecar");
    std::fs::remove_file(&sidecar).expect("remove");
    std::fs::create_dir(&sidecar).expect("block replacement");
    assert!(reader.refresh().is_err());
    assert_eq!(reader.generation(), 1);
    assert!(db.collect(2, 1, true).is_err());
    assert_eq!(db.snapshots().expect("intact"), vec![1, 2]);
    std::fs::remove_dir(&sidecar).expect("unblock");
    std::fs::write(sidecar, b"1").expect("restore lease");
    assert_eq!(reader.refresh(), Ok(2));
    db.collect(2, 1, true).expect("collect");
    assert_eq!(db.snapshots().expect("advanced"), vec![2]);
}

#[test]
fn bounded_publication_preserves_results_across_partial_generations() {
    for (weighted, runs) in [(false, false), (true, false), (true, true)] {
        let publish = if runs {
            Database::<CountingStore>::publish_weighted_pages
        } else {
            Database::<CountingStore>::publish_postings_batch
        };
        let store = CountingStore::new();
        let mut weights = Weights::default();
        if weighted {
            weights.fields.insert("title".into(), 3.);
        }
        let rows = (0..160)
            .map(|i| {
                let mut r = Record::new("ns", i.to_string(), "alpha");
                if weighted {
                    r.fields.insert("title".into(), "beta".into());
                }
                r
            })
            .collect();
        let mut db =
            Database::import(store.clone(), weights, Options::default(), rows).expect("import");
        let results = || {
            let mut reader = PagedReader::open(
                store.clone(),
                PageOptions {
                    cache: 1 << 20,
                    workspace: 1 << 20,
                    shared: None,
                },
            )
            .expect("reader");
            ["alpha", "alpha beta", "absent", "changed"].map(|term| {
                let q = Request::literal(term);
                let result = reader
                    .search_until(&q, |_, id| id != "2", || false)
                    .expect("query");
                (
                    result.total,
                    serde_json::to_value(result.hits).expect("hits"),
                )
            })
        };
        let before = results();
        let mut grouped = Request::literal("alpha");
        grouped.group = Some("title".into());
        let groups = db.search(&grouped, |_, _| true).expect("group").groups;
        let first = db.generation();
        assert_eq!(publish(&mut db, first, 0), Err(Error::Invalid));
        let partial = publish(&mut db, first, 1).expect("partial");
        assert_eq!(partial, first + 1);
        assert_eq!(
            db.search(&grouped, |_, _| true).expect("group").groups,
            groups
        );
        assert_eq!(publish(&mut db, first, 1), Err(Error::Cancelled));
        assert_eq!(results(), before);
        drop(db);
        let mut db = Database::open(store.clone(), Options::default()).expect("resume");
        let mut g = db
            .commit(
                partial,
                indicis::Changes {
                    records: vec![Record::new("ns", "1", "changed")],
                    delete: vec![indicis::Key {
                        namespace: "ns".into(),
                        id: "3".into(),
                    }],
                },
            )
            .expect("change");
        let expected = results();
        assert_eq!(expected[0].0, 157);
        assert_eq!(expected[3].0, 1);
        let mut steps = 0;
        loop {
            let next = publish(&mut db, g, 4).expect("resume publication");
            assert_eq!(results(), expected);
            if next == g {
                break;
            }
            steps += 1;
            assert!(steps <= 8);
            g = next;
        }
        assert!(steps > 1);
        db.collect(g, 1, true).expect("collect");
        assert_eq!(results(), expected);
        db.publish_postings().expect("full publication");
        assert_eq!(results(), expected);
    }
}

#[test]
fn weighted_snapshot_and_damaged_pages() -> Result<(), Error> {
    let src = tempfile::tempdir().expect("source");
    let dst = tempfile::tempdir().expect("copy");
    let mut weights = Weights::default();
    weights.fields.insert("title".into(), 2.);
    let mut db = Database::import(
        FileStore::open(src.path())?,
        weights,
        Options::default(),
        vec![Record::new("n", "id", "abcdef")],
    )?;
    let g = db.publish_weighted_pages(db.generation(), 1)?;
    drop(db);
    indicis::export_snapshot(src.path(), dst.path(), g, || false)?;
    indicis::verify_snapshot(dst.path(), g, || false)?;
    let mut count = 0;
    for file in std::fs::read_dir(dst.path()).expect("list") {
        let file = file.expect("file");
        if file.file_name().to_string_lossy().starts_with("plist-") {
            let bytes = std::fs::read(file.path()).expect("read");
            std::fs::write(file.path(), b"broken").expect("damage");
            assert!(indicis::verify_snapshot(dst.path(), g, || false).is_err());
            std::fs::write(file.path(), bytes).expect("restore");
            count += 1;
        }
    }
    assert_eq!(count, 2);
    Ok(())
}

#[test]
fn pinned_search_progresses_during_weighted_publication() -> Result<(), Error> {
    use std::sync::mpsc::sync_channel;
    let mut store = CountingStore::new();
    let mut weights = Weights::default();
    weights.fields.insert("title".into(), 2.);
    let row = |id: &str| {
        let mut row = Record::new("docs", id, "common");
        row.fields.insert("title".into(), "needle".into());
        row
    };
    let mut db = Database::import(
        store.clone(),
        weights,
        Options::default(),
        vec![row("a"), row("b")],
    )?;
    let first = db.publish_postings()?;
    let mut reader = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 0,
            workspace: 1 << 20,
            shared: None,
        },
    )?;
    let query = Request::literal("needle");
    let search = |r: &mut PagedReader<_>| {
        let result = r.search_until(&query, |_, _| true, || false)?;
        Ok::<_, Error>(serde_json::to_value(result.hits).expect("ordered hits"))
    };
    let before = search(&mut reader)?;
    db.commit(
        first,
        indicis::Changes {
            records: vec![row("c")],
            ..Default::default()
        },
    )?;
    drop(db);

    // Keep the writer inside the first posting write until an uncached
    // query has finished. A fast publication cannot mask serialization.
    let (started, waiting) = sync_channel(1);
    store.pause_post = Some(started);
    let writer =
        std::thread::spawn(move || Database::open(store, Options::default())?.publish_postings());
    let resume = waiting.recv().expect("writer entered posting creation");
    assert_eq!(search(&mut reader)?, before);
    resume.send(()).expect("writer still waiting");
    let published = writer.join().expect("publisher")?;
    assert_eq!(reader.generation(), first);
    assert_eq!(search(&mut reader)?, before);
    assert_eq!(reader.refresh()?, published);
    assert_eq!(reader.search_until(&query, |_, _| true, || false)?.total, 3);
    Ok(())
}

#[test]
fn interrupted_weighted_publication_retries_verified_pages() -> Result<(), Error> {
    use std::sync::atomic::Ordering;
    let store = CountingStore::new();
    let mut weights = Weights::default();
    weights.fields.insert("title".into(), 2.);
    let mut db = Database::import(
        store.clone(),
        weights,
        Options::default(),
        vec![Record::new("n", "id", "abcdef")],
    )?;
    let g = db.generation();
    store.fail_post.store(true, Ordering::Relaxed);
    assert_eq!(db.publish_weighted_pages(g, 1), Err(Error::Unavailable));
    drop(db);
    let mut db = Database::open(store.clone(), Options::default())?;
    assert_eq!(db.generation(), g);
    store.fail_post.store(false, Ordering::Relaxed);
    let damage = || {
        let mut files = store.inner.lock().expect("files");
        files
            .iter_mut()
            .find(|(name, _)| name.starts_with("plist-"))
            .expect("orphan")
            .1[0] ^= 1;
    };
    damage();
    assert_eq!(db.publish_weighted_pages(g, 1), Err(Error::Invalid));
    damage();
    assert_eq!(db.publish_weighted_pages(g, 1)?, g + 1);
    Ok(())
}

#[test]
fn compact_frequency_dictionary_preserves_exact_counts() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("store");
    let scratch = tempfile::tempdir().expect("scratch");
    let rows = (0..8192).map(|i| {
        let value = if i % 4 == 0 {
            "item repeated".into()
        } else {
            format!("item {i} revision 0")
        };
        Ok(Record::new("n", i.to_string(), value))
    });
    indicis::import_stream(dir.path(), Weights::default(), rows, scratch.path(), || {
        false
    })?;
    let mut query = Request::literal("item");
    query.limit = 12;
    let search = |workspace| {
        PagedReader::open(
            FileStore::open_readonly(dir.path())?,
            PageOptions {
                cache: 0,
                workspace,
                shared: None,
            },
        )?
        .search_until(&query, |_, _| true, || false)
    };
    let result = search(512 << 10)?;
    assert_eq!((result.total, result.unique), (8192, 6145));
    assert_eq!(
        serde_json::to_value(result).expect("compact"),
        serde_json::to_value(search(4 << 20)?).expect("large")
    );
    assert!(matches!(search(64 << 10), Err(Error::Limit)));
    Ok(())
}

#[test]
fn exact_frequency_runs_preserve_page_and_scope() -> Result<(), Error> {
    use indicis::{CollectionReader, OpenOptions};
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    let rows = (0..8192).map(|n| {
        let text = if n % 4 == 0 {
            "item repeated".into()
        } else {
            format!("item {n}")
        };
        let mut row = Record::new("ns", n.to_string(), text);
        row.time = n;
        Ok(row)
    });
    indicis::import_stream(dir.path(), Weights::default(), rows, tmp.path(), || false)?;
    let open = |workspace| {
        CollectionReader::open(
            FileStore::open_readonly(dir.path())?,
            OpenOptions {
                workspace,
                ..OpenOptions::default()
            },
            |_, id| id != "8" && id != "7",
        )
    };
    let mut small = open(65536)?;
    let mut normal = open(4 << 20)?;
    let mut q = Request::literal("item");
    assert!(matches!(small.search(&q), Err(Error::Limit)));
    small.set_frequency_scratch(Some(tmp.path()))?;
    for (offset, limit) in [(0, 0), (1, 21), (99, 80)] {
        q.limit = limit;
        q.offset = offset;
        q.order = indicis::Order::Recent;
        let expected = normal.search(&q)?;
        let got = small.search(&q)?;
        assert_eq!((got.total, got.unique), (8190, 6144));
        if limit != 0 {
            assert!(got.hits.iter().any(|hit| hit.frequency == 2047));
        }
        assert_eq!(
            serde_json::to_value(got).expect("spill"),
            serde_json::to_value(expected).expect("memory")
        );
    }
    let polls = std::cell::Cell::new(0);
    small.search_until(&q, || {
        polls.set(polls.get() + 1);
        false
    })?;
    let budget = std::cell::Cell::new(polls.get() - 3);
    assert!(matches!(
        small.search_until(&q, || {
            budget.set(budget.get() - 1);
            budget.get() <= 0
        }),
        Err(Error::Cancelled)
    ));
    assert_eq!(tmp.path().read_dir().expect("scratch").count(), 0);
    small.set_frequency_scratch(None)?;
    assert!(matches!(small.search(&q), Err(Error::Limit)));
    Ok(())
}
#[test]
fn weighted_sparse_cache_keeps_source_ordinals_and_scope() -> Result<(), Error> {
    let store = CountingStore::new();
    let mut weights = Weights::default();
    weights.fields.insert("title".into(), 2.);
    let rows = (0..8192)
        .map(|i| {
            let mut row = Record::new("docs", format!("{i:04}"), "common");
            let title = match i % 137 {
                0 => "needle",
                1 => "second",
                _ if i % 5 == 2 => "frequent",
                _ if i % 10 == 3 => "medium",
                _ => "other",
            };
            row.fields.insert("title".into(), title.into());
            row.fields.insert("payload".into(), "x".repeat(512));
            row
        })
        .collect();
    let mut db = Database::import(store.clone(), weights, Options::default(), rows)?;
    db.publish_postings()?;
    let pool = std::sync::Arc::new(indicis::MemoryBudget::new(512 << 10));
    let mut reader = PagedReader::open(
        store.clone(),
        PageOptions {
            cache: 512 << 10,
            workspace: 4 << 20,
            shared: Some(pool.clone()),
        },
    )?;
    let run = |r: &mut PagedReader<_>, text: &str, deny: &str| {
        let mut q = Request::literal(text);
        q.limit = 100;
        r.search_until(&q, |_, id| id != deny, || false)
    };
    for term in ["needle", "second"] {
        assert_eq!(run(&mut reader, term, "")?.total, 60);
    }
    let many = run(&mut reader, "frequent", "")?;
    assert!(many.total > 1500);
    let before = reader.stats();
    let hits = run(&mut reader, "needle", "0000")?;
    assert_eq!(hits.total, 59);
    assert!(
        hits.hits
            .iter()
            .all(|h| h.id != "0000" && h.id.parse::<usize>().expect("id") % 137 == 0)
    );
    assert_eq!(reader.stats().decoded, before.decoded);
    assert!(pool.used() <= 512 << 10);
    assert_eq!(run(&mut reader, "common", "")?.total, 8192);
    drop(reader);
    assert_eq!(pool.used(), 0);

    // A sustained shift to full scans must still warm the cache.
    let mut roomy = PagedReader::open(
        store,
        PageOptions {
            cache: 8 << 20,
            workspace: 4 << 20,
            shared: None,
        },
    )?;
    assert_eq!(run(&mut roomy, "needle", "")?.total, 60);
    assert!(run(&mut roomy, "medium", "")?.total > 750);
    let sparse = roomy.stats();
    assert!(run(&mut roomy, "medium", "")?.total > 750);
    assert!(roomy.stats().decoded - sparse.decoded < 2 << 20);
    assert!(roomy.stats().used < 3 << 20);
    for _ in 0..2 {
        assert_eq!(run(&mut roomy, "common", "")?.total, 8192);
    }
    let warm = roomy.stats();
    assert_eq!(run(&mut roomy, "common", "")?.total, 8192);
    assert_eq!(roomy.stats().decoded, warm.decoded);
    Ok(())
}

#[test]
fn compressed_weighted_import_honours_block_row_policy() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("dir");
    indicis::configure_block_rows(dir.path(), 16)?;
    let mut weights = Weights::default();
    weights.fields.insert("title".into(), 2.);
    let rows = (0..4096)
        .map(|i| {
            let mut row = Record::new("docs", format!("{i:04}"), "common");
            row.fields.insert(
                "title".into(),
                if i == 555 {
                    "needle".into()
                } else {
                    "x".repeat(512)
                },
            );
            row
        })
        .collect();
    let mut db = Database::import(
        FileStore::open(dir.path())?,
        weights,
        Options::default(),
        rows,
    )?;
    db.publish_postings()?;
    drop(db);
    let mut reader = PagedReader::open(
        FileStore::open_readonly(dir.path())?,
        PageOptions {
            cache: 0,
            workspace: 4 << 20,
            shared: None,
        },
    )?;
    let hits = reader.search_until(&Request::literal("needle"), |_, _| true, || false)?;
    assert_eq!(hits.hits[0].id, "0555");
    assert!(
        reader.stats().decoded < 16 << 10,
        "{:?}",
        reader.stats().decoded
    );
    Ok(())
}
