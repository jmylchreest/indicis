//! Stable continuation and exact spill over retained, pre-authorised snapshots.
use indicis::{
    Error, FileStore, Index, RankedBatch, Record, Request, Weights, import_stream,
    search_ranked_batch,
};

fn batch(queries: Vec<Request>, cursor: Option<String>) -> RankedBatch {
    RankedBatch {
        generation: 1,
        scope: "demo/access-1".into(),
        workers: 3,
        workspace: 1 << 20,
        decoded_bytes: 64 << 20,
        page_size: 10000,
        queries,
        cursor,
    }
}

#[test]
fn v4_ties_and_access_cross_the_response_window() {
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("runs");
    let rows = (0..10009).map(|i| Ok(Record::new("n", format!("{i:05}"), "hot")));
    import_stream(dir.path(), Weights::default(), rows, tmp.path(), || false).expect("publish");
    let store = FileStore::open_readonly(dir.path()).expect("store");
    let make = |cursor| {
        let mut q = Request::literal("hot");
        q.limit = 10007;
        q.offset = 1;
        q.stats = Some("time".into());
        batch(vec![q, Request::literal("missing")], cursor)
    };
    let run = |b| search_ranked_batch(&store, b, |_, id| id != "00002", || false);
    let first = run(make(None)).expect("page");
    assert_eq!(first.page.result.hits.len(), 10000);
    assert_eq!(first.page.result.hits[0].id, "00001");
    assert_eq!(first.page.result.hits[1].id, "00003");
    assert_eq!(first.page.result.unique, 1);
    assert_eq!(first.page.result.summary.expect("summary").count, 10008);
    let mut stale = make(first.page.next.clone());
    stale.scope.push('x');
    assert!(matches!(run(stale), Err(Error::Expired)));
    let mut next = make(first.page.next);
    next.workers = 1;
    let second = run(next).expect("deep page");
    assert_eq!(second.page.result.hits.len(), 7);
    assert_eq!(second.page.result.hits[0].id, "10002");
    assert_eq!(second.page.result.hits[6].id, "10008");
    let last = run(make(second.page.next)).expect("last");
    assert_eq!(last.index, 1);
    assert!(last.page.next.is_none());
    assert!(matches!(
        search_ranked_batch(&store, make(None), |_, _| true, || true),
        Err(Error::Cancelled)
    ));
}

#[test]
fn more_than_128_requests_and_wide_projections() {
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("runs");
    let weights = serde_json::from_str(r#"{"policy":{"text":{"kind":"text","project":true}}}"#)
        .expect("weights");
    import_stream(
        dir.path(),
        weights,
        [Ok(Record::new("n", "1", "x".repeat(65536)))],
        tmp.path(),
        || false,
    )
    .expect("store");
    let store = FileStore::open_readonly(dir.path()).expect("reader");
    let mut cursor = None;
    for i in 0..129 {
        let requests = (0..129)
            .map(|_| {
                let mut q = Request::literal("x");
                q.select.insert("text".into());
                q
            })
            .collect();
        let page = search_ranked_batch(&store, batch(requests, cursor), |_, _| true, || false)
            .expect("next");
        assert_eq!(page.index, i);
        assert!(page.page.result.hits[0].fields.contains_key("text"));
        cursor = page.page.next;
        assert_eq!(cursor.is_none(), i == 128);
    }
}

#[test]
#[ignore = "release probe for aggregate candidate and statistic counts"]
fn legacy_boundaries() {
    let mut db = Index::default();
    for i in 0..31251 {
        let mut row = Record::new("n", i.to_string(), "hot");
        row.time = i;
        db.upsert(row).expect("row");
    }
    for n in [3_999_999usize, 4_000_000, 4_000_001] {
        let mut queries: Vec<_> = (0..128)
            .map(|_| {
                let mut q = Request::literal("hot");
                q.limit = 1;
                q
            })
            .collect();
        queries[0].filter = indicis::Filter::Range(
            "time".into(),
            0,
            i64::try_from(n - 127 * 31251 - 1).expect("end"),
        );
        let out = db.search_batch(&queries, |_, _| true).expect("batch");
        assert_eq!(out.iter().map(|r| r.total).sum::<usize>(), n);
        let mut stats = Index::default();
        for start in (0..n).step_by(4000) {
            let mut row = Record::new("n", start.to_string(), "hot");
            row.metrics
                .insert("m".into(), vec![-7; (n - start).min(4000)]);
            stats.upsert(row).expect("metrics");
        }
        let mut q = Request::literal("hot");
        q.stats = Some("m".into());
        q.width = 5;
        let summary = stats
            .search(&q, |_, _| true)
            .expect("query")
            .summary
            .expect("stats");
        assert_eq!(summary.count, n);
        assert_eq!(summary.buckets[&-10], n);
        assert_eq!(summary.sum, -7 * (n as i128));
        assert_eq!((summary.p50, summary.p95), (-7, -7));
    }
}

#[test]
fn spilled_orders_match_authorised_scan() {
    let dir = tempfile::tempdir().expect("store");
    let scratch = tempfile::tempdir().expect("scratch");
    let mut oracle = Index::default();
    let rows = (0..1800).map(|i| {
        let mut r = Record::new("n", i.to_string(), format!("hot {}", i % 89));
        r.time = i % 13;
        r.fields.insert("kind".into(), format!("group-{}", i % 5));
        r.numbers.insert("value".into(), i - 900);
        r.vectors
            .insert("v".into(), vec![1., if i % 3 == 0 { 0.5 } else { 0.25 }]);
        oracle.upsert(r.clone())?;
        Ok(r)
    });
    import_stream(dir.path(), Weights::default(), rows, scratch.path(), || {
        false
    })
    .expect("publish");
    let store = FileStore::open_readonly(dir.path()).expect("store");
    let allow = |_: &str, id: &str| !id.ends_with('3');
    for source in [
        r#"{"text":"hot","limit":11,"offset":53,"stats":"value","width":5}"#,
        r#"{"text":"hot","limit":11,"offset":53,"order":"recent"}"#,
        r#"{"text":"hot","limit":11,"offset":53,"order":{"desc":"value"}}"#,
        r#"{"text":"hot","limit":11,"offset":53,"group":"kind","distinct":true,"explain":true,"vector":{"field":"v","metric":"dot","values":[1,1]}}"#,
    ] {
        let query = serde_json::from_str(source).expect("query");
        let mut expected = oracle.search(&query, allow).expect("scan");
        expected.generation = 1;
        let page =
            search_ranked_batch(&store, batch(vec![query], None), allow, || false).expect("page");
        assert_eq!(
            serde_json::to_value(page.page.result).expect("page"),
            serde_json::to_value(expected).expect("oracle")
        );
    }
}
