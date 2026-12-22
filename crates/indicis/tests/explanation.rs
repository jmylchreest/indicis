//! Score accounting and disclosure limits.
use indicis::{Error, Index, Record, Request, Weights};
use serde_json::{Value, json};

#[test]
fn explained_hits() -> Result<(), Box<dyn std::error::Error>> {
    let weights: Weights = serde_json::from_value(json!({
    "fields":{"text":1,"restricted":2},
    "policy":{"text":{"kind":"text","highlight":true},"restricted":{"kind":"text"}}
    }))?;
    let mut db = Index::new(weights)?;
    for (ns, id) in [
        ("session", "a"),
        ("durable", "b"),
        ("durable", "c"),
        ("denied", "hidden"),
    ] {
        let mut record = Record::new(ns, id, "SearchSymbols");
        record
            .fields
            .insert("restricted".into(), "private-token".into());
        db.upsert(record)?;
    }
    let search = |explain, offset| -> Result<Value, Box<dyn std::error::Error>> {
        let q: Request = serde_json::from_value(
            json!({"text":"SearchSymbols private-token","explain":explain,"offset":offset,"context":{"namespaces":{"durable":3}}}),
        )?;
        Ok(serde_json::to_value(
            db.search(&q, |ns, _| ns != "denied")?,
        )?)
    };
    let mut enabled = search(true, 0)?;
    assert_eq!(enabled["total"], 3);
    assert_eq!(enabled["hits"][0]["id"], "b");
    assert_eq!(enabled["hits"][1]["explanation"]["decided_by"], "id");
    assert_eq!(enabled["hits"][2]["explanation"]["decided_by"], "score");
    assert_eq!(enabled["hits"][0]["explanation"]["fields"], json!(["text"]));
    assert_eq!(enabled["hits"][0]["explanation"]["lexical"], 12.);
    assert_eq!(enabled["hits"][0]["explanation"]["context"], 3.);
    assert_eq!(enabled["hits"][0]["score"], 15.);
    for key in [
        "restricted",
        "private-token",
        "SearchSymbols",
        "denied",
        "hidden",
    ] {
        assert!(!enabled.to_string().contains(key));
    }
    assert_eq!(search(true, 1)?["hits"][0]["id"], "c");
    for hit in enabled["hits"].as_array_mut().expect("hits") {
        hit.as_object_mut().expect("hit").remove("explanation");
    }
    assert_eq!(enabled, search(false, 0)?);
    let q: Request = serde_json::from_value(json!({"text":"x","explain":true,"limit":129}))?;
    assert!(matches!(db.search(&q, |_, _| true), Err(Error::Limit)));
    Ok(())
}

#[test]
fn hybrid() -> Result<(), Box<dyn std::error::Error>> {
    let mut db = Index::default();
    for (id, text, x) in [("a", "SearchSymbols", 1.), ("b", "SearchSymbolsAlt", 2.)] {
        let mut r = Record::new("code", id, text);
        r.vectors.insert("v".into(), vec![x]);
        db.upsert(r)?;
    }
    let q: Request = serde_json::from_value(
        json!({"text":"SearchSymbols","explain":true,"vector":{"field":"v","values":[1],"metric":"dot"}}),
    )?;
    let hits = serde_json::to_value(db.search(&q, |_, _| true)?.hits)?;
    let e = &hits[0]["explanation"];
    assert_eq!(e["transform"], "reciprocal_rank");
    assert_eq!(e["lexical_rank"], 1);
    assert_eq!(e["vector_rank"], 2);
    assert!((hits[0]["score"].as_f64().expect("score") - 1. / 61. - 1. / 62.).abs() < 1e-12);
    Ok(())
}

#[test]
fn recent_preserves_integer_order() -> Result<(), Box<dyn std::error::Error>> {
    let mut db = Index::default();
    for (id, time) in [("a", i64::MAX - 1), ("b", i64::MAX)] {
        let mut row = Record::new("code", id, "SearchSymbols");
        row.time = time;
        db.upsert(row)?;
    }
    let mut q = Request::literal("SearchSymbols");
    q.order = indicis::Order::Recent;
    q.explain = true;
    let hits = db.search(&q, |_, _| true)?.hits;
    assert_eq!(hits[0].id, "b");
    let e = hits[1].explanation.as_ref().expect("explained");
    assert_eq!(e.transform, "recent");
    assert_eq!(e.decided_by, "time");
    Ok(())
}
