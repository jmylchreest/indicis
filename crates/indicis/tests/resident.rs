//! Differential contracts for resident execution.
use indicis::{Database, Error, FileStore, Options, Record, Request, Resident, Weights};
#[test]
fn resident_matches_disk() {
    let dir = tempfile::tempdir().expect("dir");
    let rows = (0..500)
        .map(|i| {
            let mut r = Record::new(
                format!("n{}", i % 2),
                i.to_string(),
                format!("git\tgit row{} arrow λ", i % 27),
            );
            r.time = i % 8;
            r.vectors.insert(
                "v".into(),
                vec![1., f32::from(u16::try_from(i).expect("small"))],
            );
            r
        })
        .collect();
    let mut db = Database::import(
        FileStore::open(dir.path()).expect("store"),
        Weights::default(),
        Options::default(),
        rows,
    )
    .expect("import");
    let allowed = |_: &str, id: &str| id != "3";
    let hot = db.resident(allowed).expect("open");
    for json in [
        r#"{"order":"recent","text":"git","offset":6}"#,
        r#"{"order":"recent","text":"it"}"#,
        r#"{"order":"recent","text":"row2 git","distinct":true}"#,
        r#"{"order":"recent","text":"λ"}"#,
        r#"{"order":"recent","text":"row"}"#,
        r#"{"order":"recent","text":"git row","offset":8}"#,
        r#"{"order":"recent","text":"git 2","offset":4}"#,
        r#"{"order":"recent","text":"git row26"}"#,
        r#"{"order":"recent","text":"absent"}"#,
        r#"{"order":"recent","text":"","limit":0}"#,
        r#"{"text":"git","highlight":true}"#,
        r#"{"vector":{"field":"v","values":[1,2],"metric":"l2"}}"#,
        r#"{"vector":{"field":"v","values":[1,2],"metric":"cosine"}}"#,
    ] {
        let q: Request = serde_json::from_str(json).expect("query");
        let got = hot.search(&q).expect("resident");
        let expected = db.search(&q, allowed).expect("disk");
        assert_eq!(
            serde_json::to_value(got).expect("json"),
            serde_json::to_value(expected).expect("json"),
            "{json}"
        );
    }
    assert!(matches!(
        hot.search_until(&Request::default(), || true),
        Err(Error::Cancelled)
    ));
}
#[test]
fn batch_last_wins() {
    let batch=serde_json::from_str(r#"{"version":1,"records":[{"namespace":"a","id":"1","text":"old"},{"namespace":"a","id":"1","text":"new"}]}"#).expect("batch");
    let hot = Resident::from_batch(batch).expect("open");
    assert_eq!(
        hot.search(&Request::literal("old")).expect("query").total,
        0
    );
}

#[test]
fn generation_changes_expire_hot_views() {
    let dir = tempfile::tempdir().expect("dir");
    let mut db = Database::import(
        FileStore::open(dir.path()).expect("store"),
        Weights::default(),
        Options::default(),
        vec![Record::new("a", "1", "secret")],
    )
    .expect("init");
    let hot = db.resident(|_, _| true).expect("resident");
    let q = Request::literal("secret");
    db.commit(
        1,
        indicis::Changes {
            records: vec![],
            delete: vec![indicis::Key {
                namespace: "a".into(),
                id: "1".into(),
            }],
        },
    )
    .expect("purge");
    assert!(matches!(hot.search(&q), Err(Error::Cancelled)));
    let empty = db.resident(|_, _| true).expect("resident");
    assert_eq!(empty.search(&q).expect("search").total, 0);
    drop(db);
    assert!(matches!(empty.search(&q), Err(Error::Cancelled)));
}

#[test]
fn durable_recent_and_incremental_refresh() {
    let dir = tempfile::tempdir().expect("dir");
    let rows = (0..4800)
        .map(|i| {
            let mut r = Record::new("n", i.to_string(), format!("git row{} λ", i % 733));
            r.time = i % 107;
            r
        })
        .collect();
    let mut db = Database::import(
        FileStore::open(dir.path()).expect("lease"),
        Weights::default(),
        Options::default(),
        rows,
    )
    .expect("import");
    let mut view = db.resident(|_, _| true).expect("load");
    db.commit(
        1,
        indicis::Changes {
            records: vec![Record::new("n", "42", "replaced")],
            delete: vec![],
        },
    )
    .expect("commit");
    let allow = |_: &str, id: &str| id != "137";
    let reused = db.refresh(&mut view, allow).expect("refresh");
    assert!(reused > 0 && reused < 32);
    for term in [
        "g", "it", "λ", "row", "row7", "row73", "git 3", "replaced", "absent", "",
    ] {
        for distinct in [false, true] {
            let mut q = Request::literal(term);
            q.order = indicis::Order::Recent;
            q.offset = 2;
            q.distinct = distinct;
            let expected = db.search_at(2, &q, allow).expect("oracle");
            let keys = db.recent(&q, allow, || false).expect("keys");
            assert_eq!(
                keys.iter()
                    .map(|k| (&k.namespace, &k.id))
                    .collect::<Vec<_>>(),
                expected
                    .hits
                    .iter()
                    .map(|h| (&h.namespace, &h.id))
                    .collect::<Vec<_>>()
            );
            let hot = view.search(&q).expect("hot");
            let cold = db.search(&q, allow).expect("cold");
            for got in [hot, cold] {
                assert_eq!(
                    serde_json::to_value(got).expect("json"),
                    serde_json::to_value(&expected).expect("json"),
                    "{term}"
                );
            }
        }
    }
    db.refresh(&mut view, |_, _| true).expect("restore");
    assert_eq!(
        view.search(&Request::default()).expect("search").total,
        4800
    );
}

#[test]
fn exact_vector_tiles_match_scalar_oracle() {
    let dir = tempfile::tempdir().expect("dir");
    let mut rows = Vec::new();
    for i in 1..=777u16 {
        let mut r = Record::new("a", i.to_string(), format!("cmd {}", i % 5));
        r.time = i64::from(i % 17);
        r.vectors.insert(
            "v".into(),
            (1..=13)
                .map(|j| f32::from((i * j) % 239) / 39. - 1.)
                .collect(),
        );
        rows.push(r);
    }
    let mut db = Database::import(
        FileStore::open(dir.path()).expect("store"),
        Weights::default(),
        Options::default(),
        rows,
    )
    .expect("load");
    let hot = db.resident(|_, _| true).expect("hot");
    for metric in ["cosine", "dot", "l2"] {
        let q:Request=serde_json::from_value(serde_json::json!({
            "vector":{"field":"v","metric":metric,"values":[1.5,-2.3,0.,8.,5.,1.,0.,2.,6.,1.,5.,2.,8.]},
            "offset":3,"limit":37
        })).expect("request");
        let expected = db.search_at(1, &q, |_, _| true).expect("scan");
        assert!(db.explain(&q).expect("plan").direct);
        for result in [hot.search(&q), db.search(&q, |_, _| true)] {
            assert_eq!(
                serde_json::to_value(result.expect("query")).expect("json"),
                serde_json::to_value(&expected).expect("json"),
                "{metric}"
            );
        }
    }
}

#[test]
fn sparse_denied_vectors_and_cancellation() {
    let dir = tempfile::tempdir().expect("dir");
    let mut rows = vec![
        Record::new("a", "0", "x"),
        Record::new("a", "1", "x"),
        Record::new("a", "2", "x"),
    ];
    rows[1].vectors.insert("v".into(), vec![1.]);
    rows[2].vectors.insert("v".into(), vec![1., 2.]);
    let mut db = Database::import(
        FileStore::open(dir.path()).expect("store"),
        Weights::default(),
        Options::default(),
        rows,
    )
    .expect("load");
    let q: Request =
        serde_json::from_str(r#"{"vector":{"field":"v","metric":"l2","values":[1,2]}}"#)
            .expect("request");
    let result = db.search(&q, |_, id| id != "1").expect("eligible");
    assert_eq!((result.total, result.hits[0].frequency), (1, 1));
    assert!(matches!(db.search(&q, |_, _| true), Err(Error::Invalid)));
    let mut recent = Request::literal("x");
    recent.order = indicis::Order::Recent;
    assert!(matches!(
        db.recent(&recent, |_, _| true, || true),
        Err(Error::Cancelled)
    ));
}

#[test]
fn host_edits_reuse_chunks_and_preserve_previous_view() {
    let raw = Resident::from_batch(indicis::Batch {
        version: 1,
        weights: Weights::default(),
        queries: vec![],
        records: (0..9000)
            .map(|i| Record::new("ns", i.to_string(), "prior"))
            .collect(),
    })
    .expect("host");
    let changes = || indicis::Changes {
        records: vec![Record::new("ns", "0", "replacement")],
        delete: vec![],
    };
    let polls = std::cell::Cell::new(0);
    assert!(matches!(
        raw.edited_until(changes(), || {
            polls.set(polls.get() + 1);
            polls.get() == 2
        }),
        Err(Error::Cancelled)
    ));
    let (next, reused) = raw.edited_until(changes(), || false).expect("retry");
    assert_eq!(reused, 1);
    let q = Request::literal("replacement");
    assert_eq!(next.search(&q).expect("new").total, 1);
    assert_eq!(raw.search(&q).expect("old").total, 0);
}
