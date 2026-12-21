//! Compare the full result against an explicit scan before and after storage changes.
use indicis::{
    Changes, Database, Diagnostics, Engine, FileStore, Options, Record, Request, Resident,
    ResidentOptions, Selection, Weights,
};
use serde_json::{json, to_value};

fn check(view: &Resident) {
    let scan = Selection {
        engines: vec![Engine::Scan],
        ..Selection::default()
    };
    let indexed = Selection {
        engines: vec![Engine::Equality],
        ..Selection::default()
    };
    for predicate in [
        json!({"exists":"tags"}),
        json!({"missing":"tags"}),
        json!({"null":"tags"}),
        json!({"prefix":["path","src/"]}),
        json!({"contains":["path","pkg/"]}),
        json!({"range":["time",1,20]}),
        json!({"range":["n",-40,1]}),
        json!({"range":["metrics",0,2]}),
        json!({"range":["absent",1,100]}),
        json!({"any":[]}),
        json!({"all":[]}),
        json!({"not":{"any":[{"null":"tags"},{"missing":"tags"},{"eq":["tags","red"]}]}}),
        json!({"all":[{"not":{"range":["n",1,4]}},{"any":[{"eq":["tags","blue"]},{"missing":"tags"}]}]}),
    ] {
        let q: Request = serde_json::from_value(json!({"filter":predicate})).expect("predicate");
        let mut stats = Diagnostics::default();
        let actual = view
            .search_with(&q, &indexed, Some(&mut stats))
            .expect("indexed");
        let expected = view.search_with(&q, &scan, None).expect("scan");
        assert_eq!(stats.filter_rows, expected.total, "{predicate}");
        assert_eq!(stats.rows_visited, expected.total, "{predicate}");
        assert_eq!(
            to_value(actual).expect("actual"),
            to_value(expected).expect("expected"),
            "{predicate}"
        );
    }
}

#[test]
fn updates_and_collection() {
    let dir = tempfile::tempdir().expect("dir");
    let rows = (0..520)
        .map(|i| {
            let mut row = Record::new("ns", i.to_string(), "term");
            row.time = i;
            row.numbers.insert("n".into(), i - 40);
            row.metrics.insert("metrics".into(), vec![i, -i, 2 * i]);
            row.fields.insert("path".into(), format!("src/pkg/{i}"));
            match i % 4 {
                0 => {
                    row.tags.insert(
                        "tags".into(),
                        vec!["red".into(), "blue".into(), "blue".into()],
                    );
                }
                1 => {
                    row.tags.insert("tags".into(), vec![]);
                }
                2 => {
                    row.nulls.insert("tags".into());
                }
                _ => {}
            }
            row
        })
        .collect();
    let mut db = Database::import(
        FileStore::open(dir.path()).expect("open"),
        Weights::default(),
        Options::default(),
        rows,
    )
    .expect("seed");
    let mut view = db
        .resident(|_, id| id != "1")
        .expect("view")
        .configured(ResidentOptions {
            engines: vec![Engine::Equality],
            budget: 8 << 20,
            ..ResidentOptions::default()
        })
        .expect("configure");
    check(&view);
    let generation = db
        .commit(
            1,
            Changes {
                records: vec![Record::new("ns", "0", "term")],
                delete: vec![],
            },
        )
        .expect("update");
    db.refresh(&mut view, |_, id| id != "1").expect("refresh");
    db.collect(generation, 1, true).expect("collect");
    check(&view);
}
