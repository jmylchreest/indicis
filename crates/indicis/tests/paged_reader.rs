//! Paged search must preserve exact direct results even without retention.
use indicis::{
    Database, Error, FileStore, Options, PageOptions, PagedReader, Record, Request, Weights,
};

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
