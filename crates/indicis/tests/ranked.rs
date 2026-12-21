//! Ranked application queries, policies and snapshot boundaries.
use indicis::{Context, Error, Filter, Index, Order, Record, Request, Weights};

fn settings() -> Weights {
    serde_json::from_str(
        r#"{
        "fields":{"text":1,"title":3,"cwd":1},
        "policy":{
            "text":{"kind":"text","highlight":true},
            "title":{"kind":"text","analyzer":"identifier-1","highlight":true},
            "cwd":{"kind":"path","analyzer":"path-1","filter":true},
            "exit":{"kind":"integer","filter":true,"sort":true}
        }
    }"#,
    )
    .expect("settings")
}

#[test]
fn original_offsets_and_no_restricted_spans() {
    let mut db = Index::new(settings()).expect("index");
    let mut r = Record::new("one", "1", "echo İstanbul");
    r.fields.insert("title".into(), "İstanbulHTTPClient".into());
    r.fields.insert("cwd".into(), "/private/client".into());
    db.upsert(r).expect("write");
    let mut q = Request::literal("client");
    q.highlight = true;
    let result = db.search(&q, |_, _| true).expect("query");
    let spans = &result.hits[0].spans;
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].field, "title");
    assert_eq!(
        &"İstanbulHTTPClient"[spans[0].start..spans[0].end],
        "Client"
    );
    q.text = "private".into();
    assert!(
        db.search(&q, |_, _| true).expect("query").hits[0]
            .spans
            .is_empty()
    );
    q.filter = Filter::Eq("title".into(), "secret".into());
    assert!(db.search(&q, |_, _| true).is_err());
    let mut bad = Record::new("one", "2", "x");
    bad.fields.insert("exit".into(), "0".into());
    assert!(db.upsert(bad).is_err());
}

#[test]
fn global_cursor_and_context() {
    let mut a = Index::new(settings()).expect("a");
    let mut b = Index::new(settings()).expect("b");
    for (db, ns, time) in [(&mut a, "a", 100), (&mut b, "b", 1)] {
        let mut row = Record::new(ns, "1", "git log");
        row.time = time;
        row.fields.insert("cwd".into(), format!("/{ns}"));
        db.upsert(row).expect("add");
    }
    let mut q = Request::literal("git");
    q.context = Some(
        serde_json::from_str::<Context>(
            r#"{"preferences":[{"filter":{"eq":["cwd","/b"]},"weight":5}]}"#,
        )
        .expect("context"),
    );
    q.limit = 1;
    let snap = a.clone();
    let mut pages = Index::cursor(vec![&snap, &b], &q, |_, _| true, 4).expect("cursor");
    let hit = pages
        .next_page(4)
        .expect("page")
        .expect("first")
        .hits
        .remove(0);
    assert_eq!(hit.namespace, "b");
    assert_eq!(hit.frequency, 2);
    assert!(a.purge("a", "1"));
    assert!(matches!(pages.next_page(4), Err(Error::Expired)));
    drop(pages);
    q.order = Order::Recent;
    assert!(Index::search_many(&[&a, &b], &q, |_, _| true).is_err());
}

fn record(n: i64) -> Record {
    let mut r = Record::new(
        format!("host-{}", n % 3),
        n.to_string(),
        format!("git log {}", n % 11),
    );
    r.time = n % 17;
    r.fields.insert("shell".into(), format!("shell-{}", n % 2));
    r.numbers.insert("exit".into(), n % 4);
    r.vectors
        .insert("v".into(), vec![if n % 5 == 0 { 1. } else { 0. }, 1.]);
    r
}

#[test]
fn combined_rank_and_cursor_equivalence() {
    let mut combined = Index::default();
    let mut parts = [Index::default(), Index::default(), Index::default()];
    for i in 0..97 {
        combined.upsert(record(i)).expect("record");
        parts[usize::try_from(i % 3).expect("slot")]
            .upsert(record(i))
            .expect("partition");
    }
    let sources = [&parts[2], &parts[0], &parts[1]];
    let allow = |_: &str, id: &str| !id.ends_with('7');
    for query in [
        r#"{"text":"git","distinct":true,"group":"shell","stats":"exit","filter":{"range":["exit",0,2]}}"#,
        r#"{"text":"log 1","highlight":true,"vector":{"field":"v","metric":"cosine","values":[0,1]}}"#,
        r#"{"text":"git log","context":{"frequency":2,"recency":3,"proximity":1,"now":25,"namespaces":{"host-2":1}}}"#,
        r#"{"order":"recent","distinct":true}"#,
        r#"{"order":"frequency"}"#,
        r#"{"order":{"frecency":30}}"#,
    ] {
        let mut q: Request = serde_json::from_str(query).expect("query");
        q.limit = 200;
        let expected = combined.search(&q, allow).expect("oracle");
        let global = Index::search_many(&sources, &q, allow).expect("global");
        assert_eq!(global.total, expected.total);
        assert_eq!(global.unique, expected.unique);
        assert_eq!(global.groups, expected.groups);
        assert_eq!(global.generations.len(), 3);
        assert_eq!(
            serde_json::to_value(&global.summary).expect("summary"),
            serde_json::to_value(&expected.summary).expect("summary")
        );
        assert_eq!(
            serde_json::to_value(&global.hits).expect("hits"),
            serde_json::to_value(&expected.hits).expect("hits")
        );
        q.limit = 4;
        let mut cursor = Index::cursor(sources.to_vec(), &q, allow, 8).expect("cursor");
        let mut hits = Vec::new();
        while let Some(page) = cursor.next_page(8).expect("next") {
            hits.extend(page.hits);
            assert!(hits.len() <= expected.hits.len());
        }
        assert_eq!(
            serde_json::to_value(hits).expect("hits"),
            serde_json::to_value(expected.hits).expect("hits")
        );
    }
}

#[test]
fn fail_closed_and_revoke() {
    let mut a = Index::default();
    let mut b = Index::default();
    a.upsert(record(1)).expect("a");
    b.upsert(record(4)).expect("b");
    let q = Request::literal("git");
    assert!(matches!(
        Index::search_many(&[&a, &b], &q, |_, _| true),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        Index::search_many_until(&[&a], &q, |_, _| true, || true),
        Err(Error::Cancelled)
    ));
    let mut pages = Index::cursor(vec![&a], &q, |_, _| true, 1).expect("cursor");
    assert!(matches!(pages.next_page(2), Err(Error::Expired)));
    assert!(matches!(pages.next_page(1), Err(Error::Expired)));
    let other = Index::new(settings()).expect("index");
    assert!(Index::search_many(&[&a, &other], &q, |_, _| true).is_err());
    let mut missing = Request::default();
    missing.minimum_revisions.insert("absent".into(), 1);
    assert!(matches!(
        Index::search_many(&[&a], &missing, |_, _| true),
        Err(Error::Unavailable)
    ));
}

#[test]
fn folded_spans_and_merged_highlights() {
    let mut db = Index::default();
    db.upsert(Record::new("a", "1", "İSTANBUL λog"))
        .expect("write");
    let mut q = Request::parse(r#""istanbul λ""#).expect("syntax");
    q.analyzer = Some(indicis::Analyzer::Simple);
    q.highlight = true;
    let result = db.search(&q, |_, _| true).expect("query");
    let hit = &result.hits[0];
    assert_eq!(
        hit.highlights("text", "İSTANBUL λog").expect("marks"),
        [("İSTANBUL λ", true), ("og", false)]
    );
    assert!(hit.highlights("text", "short").is_err());
    let mut q = Request::literal("STAN ANBU");
    q.highlight = true;
    let result = db.search(&q, |_, _| true).expect("query");
    assert_eq!(
        result.hits[0]
            .highlights("text", "İSTANBUL λog")
            .expect("marks"),
        [("İ", false), ("STANBU", true), ("L λog", false)]
    );
}

#[test]
fn context_defaults_overrides_and_no_content_leak() {
    let mut w = settings();
    w.context = Some(
        serde_json::from_str(
            r#"{"proximity":4,"preferences":[{"filter":{"range":["exit",0,0]},"weight":1}]}"#,
        )
        .expect("context"),
    );
    let mut db = Index::new(w).expect("index");
    for (id, text, t) in [
        ("1", "git log private-canary", 1),
        ("2", "git very long log", 4),
        ("denied", "git log", 10),
    ] {
        let mut r = Record::new("a", id, text);
        r.time = t;
        r.numbers.insert("exit".into(), 0);
        db.upsert(r).expect("write");
    }
    let allow = |_: &str, id: &str| id != "denied";
    let mut q = Request::literal("git log");
    q.highlight = true;
    let result = db.search(&q, allow).expect("rank");
    assert_eq!(result.hits[0].id, "1");
    assert_eq!(result.total, 2);
    let output = serde_json::to_string(&result).expect("output");
    assert!(!output.contains("private-canary") && !output.contains("denied"));
    q.context = Some(Context::default());
    assert_eq!(db.search(&q, allow).expect("override").hits[0].id, "2");
    q.context = None;
    q.order = Order::Recent;
    let recent = db.search(&q, allow).expect("recent");
    assert_eq!(recent.hits[0].id, "2");
    assert!(recent.hits[0].context.is_none());
    for raw in [
        r#"{"group":"cwd"}"#,
        r#"{"stats":"exit"}"#,
        r#"{"order":{"desc":"title"}}"#,
        r#"{"context":{"recency":1}}"#,
        r#"{"context":{"preferences":[{"filter":{"exists":"title"},"weight":1}]}}"#,
    ] {
        let invalid: Request = serde_json::from_str(raw).expect("request");
        assert!(db.search(&invalid, allow).is_err());
    }
}

#[test]
fn policy_applies_to_replication_and_fuzzy_queries() {
    use indicis::{Kind, Schema};
    let mut db = Index::new(settings()).expect("settings");
    let mut schema = Schema::default();
    schema.fields.insert("private".into(), Kind::Text);
    let mut invalid = Record::new("r", "1", "hello");
    invalid.fields.insert("private".into(), "blocked".into());
    assert!(db.install("r", 1, &schema, vec![invalid]).is_err());
    schema.fields.insert("title".into(), Kind::Text);
    let mut row = Record::new("r", "1", "hello");
    row.fields.insert("title".into(), "HTTPClient".into());
    db.install("r", 1, &schema, vec![row]).expect("install");
    let mut q = Request::literal("clent");
    q.highlight = true;
    q.fuzzy = true;
    q.minimum_revisions.insert("r".into(), 1);
    let result = Index::search_many(&[&db], &q, |_, _| true).expect("fuzzy");
    assert_eq!(
        result.hits[0]
            .highlights("title", "HTTPClient")
            .expect("spans"),
        [("HTTP", false), ("Client", true)]
    );
    let snap = db.clone();
    let mut cursor = Index::cursor(vec![&snap], &q, |_, _| true, 1).expect("cursor");
    db.lock("r").expect("lock");
    assert!(matches!(cursor.next_page(1), Err(Error::Expired)));
}

#[test]
fn denied_values_never_enter_context_or_hybrid_ranking() {
    let mut db = Index::default();
    let mut hidden = Record::new("r", "denied", "hidden");
    hidden.vectors.insert("v".into(), vec![1.]);
    hidden
        .fields
        .insert("label".into(), "private-canary".into());
    db.upsert(hidden).expect("insert");
    db.upsert(record(3)).expect("insert");
    let request: Request = serde_json::from_str(r#"{"text":"git","highlight":true,"group":"label","vector":{"field":"v","values":[0,1],"metric":"dot"},"context":{"preferences":[{"filter":{"exists":"label"},"weight":3}]}}"#).expect("request");
    let page = db
        .search(&request, |ns, _| ns != "r")
        .expect("excluded invalid vector");
    assert_eq!(page.total, 1);
    assert!(page.groups.is_empty());
    assert!(
        !serde_json::to_string(&page)
            .expect("json")
            .contains("private-canary")
    );
}
