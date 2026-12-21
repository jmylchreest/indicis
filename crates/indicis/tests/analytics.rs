//! Shared execution and typed attributes.
use indicis::{Index, Record, Request, Weights};
#[test]
fn aggregate_and_project() {
    let weights:Weights=serde_json::from_str(r#"{"policy":{"text":{"kind":"text"},"tags":{"kind":"keywords","aggregate":true,"filter":true,"project":true},"shell":{"kind":"keyword","aggregate":true},"duration":{"kind":"integers","aggregate":true,"filter":true},"path":{"kind":"path","filter":true,"project":true}}}"#).expect("policy");
    let mut index = Index::new(weights.clone()).expect("index");
    let r:Record=serde_json::from_str(r#"{"namespace":"n","id":"1","text":"git","tags":{"tags":["rust","rust","cli"]},"metrics":{"duration":[1,3]},"fields":{"shell":"zsh"},"nulls":["path"]}"#).expect("record");
    let tmp = tempfile::tempdir().expect("dir");
    let mut db = indicis::Database::import(
        indicis::FileStore::open(tmp.path()).expect("store"),
        weights,
        indicis::Options::default(),
        vec![r.clone()],
    )
    .expect("import");
    index.upsert(r).expect("add");
    let q:Request=serde_json::from_str(r#"{"filter":{"all":[{"null":"path"},{"eq":["tags","rust"]},{"range":["duration",3,4]},{"not":{"missing":"path"}}]},"select":["tags","path"],"facets":["tags"],"aggregate":{"by":["shell","tags"],"metric":"duration"}}"#).expect("query");
    let result = index.search(&q, |_, _| true).expect("search");
    let disk = db.search(&q, |_, _| true).expect("direct");
    assert_eq!(
        serde_json::to_value(disk).expect("json"),
        serde_json::to_value(&result).expect("json")
    );
    assert_eq!(result.facets["tags"]["rust"], 1);
    assert_eq!(
        result.aggregate.expect("summary").children["zsh"].children["cli"].sum,
        4
    );
    let projected = serde_json::to_value(&result.hits[0].fields).expect("json");
    assert!(projected["path"].is_null() && projected.get("path").is_some());
    assert!(projected.get("text").is_none());
}

#[test]
fn batch_checks_once_and_refuses_unapproved_fields() {
    let mut index = Index::new(Weights::default()).expect("index");
    for id in ["1", "2", "3"] {
        index
            .upsert(Record::new("a", id, "private"))
            .expect("record");
    }
    let calls = std::cell::Cell::new(0);
    let queries = [Request::literal("priv"), Request::literal("ate")];
    let hits = index
        .search_batch(&queries, |_, id| {
            calls.set(calls.get() + 1);
            id != "2"
        })
        .expect("batch");
    assert_eq!(calls.get(), 3);
    for (q, out) in queries.iter().zip(hits) {
        assert_eq!(out.total, 2);
        assert_eq!(
            serde_json::to_value(out).expect("json"),
            serde_json::to_value(index.search(q, |_, id| id != "2").expect("single"))
                .expect("json")
        );
        assert!(
            !serde_json::to_string(&index.explain(q).expect("plan"))
                .expect("encode")
                .contains(&q.text)
        );
    }
    for field in [
        r#"{"select":["text"]}"#,
        r#"{"facets":["text"]}"#,
        r#"{"aggregate":{"by":["text"]}}"#,
    ] {
        let q = serde_json::from_str(field).expect("request");
        assert!(index.search(&q, |_, _| true).is_err());
    }
}
