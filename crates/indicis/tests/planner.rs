//! Full-result differential tests against the owned, unindexed scorer.
use indicis::{
    Batch, Diagnostics, Engine, Error, Index, Record, Request, Resident, ResidentOptions,
    Selection, Weights,
};
use serde_json::{json, to_value};

fn options() -> ResidentOptions {
    ResidentOptions {
        trigram_fields: Vec::new(),
        engines: vec![Engine::Trigram, Engine::Equality],
        prepare: true,
        budget: 16 << 20,
    }
}
fn view(rows: Vec<Record>, weights: Weights) -> Resident {
    Resident::from_batch(Batch {
        version: 1,
        records: rows,
        weights,
        queries: vec![],
    })
    .expect("view")
}

#[test]
fn counters_and_scope() {
    let raw = view(
        vec![
            Record::new("ns", "private", "alpha"),
            Record::new("ns", "other", "beta"),
            Record::new("ns", "private", "alphabet"),
        ],
        Weights::default(),
    );
    let hot = raw.configured(options()).expect("configure");
    let auto = Selection::default();
    let mut stats = Diagnostics::default();
    for (query, visits, hits) in [
        (json!({"text":"alpha"}), 1, 1),
        (json!({"text":"zzzz"}), 0, 0),
        (json!({"filter":{"eq":["text","beta"]}}), 1, 1),
    ] {
        let q: Request = serde_json::from_value(query).expect("request");
        hot.search_with(&q, &auto, Some(&mut stats))
            .expect("search");
        assert_eq!(
            (
                stats.rows_visited,
                stats.candidates_scored,
                stats.hits_returned
            ),
            (visits, hits, hits)
        );
        assert_eq!(stats.records_materialised, 0);
        let data = to_value(&stats).expect("json").to_string();
        assert!(
            !["alpha", "zzzz", "private", "beta", "other"]
                .iter()
                .any(|v| data.contains(v))
        );
    }
    let q = Request::literal("alpha");
    let force = Selection {
        engines: vec![Engine::Trigram],
        ..Selection::default()
    };
    assert!(matches!(raw.explain(&q, &force), Err(Error::Unavailable)));
    assert_eq!(hot.explain(&q, &force).expect("plan").generation, 3);
    let tiny = raw
        .configured(ResidentOptions {
            budget: 1,
            ..options()
        })
        .expect("fallback");
    assert!(
        tiny.explain(&q, &auto)
            .expect("plan")
            .fallback
            .contains(&"budget")
    );
    assert_eq!(tiny.search(&q).expect("search").total, 1);
    assert!(matches!(
        hot.search_with_until(&q, &auto, None, || true),
        Err(Error::Cancelled)
    ));
    let stale = Selection {
        generation: Some(2),
        ..Selection::default()
    };
    assert!(matches!(
        hot.search_with(&q, &stale, None),
        Err(Error::Cancelled)
    ));
}

#[test]
fn mixed_fields_match_owned_scan() {
    let weights: Weights = serde_json::from_value(json!({
        "fields":{"text":4,"sig":2,"doc":1},
        "policy":{
            "text":{"kind":"text","analyzer":"identifier-1","highlight":true},
            "sig":{"kind":"text","analyzer":"identifier-1","highlight":true},
            "doc":{"kind":"text","highlight":true,"project":true},
            "lang":{"kind":"keyword","aggregate":true,"filter":true}
        }
    }))
    .expect("weights");
    let mut seed = 9_u32;
    let mut pick = |n: usize| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed as usize >> 8) % n
    };
    let words = [
        "",
        "HTTPClient",
        "get_HTTP_client",
        "Café",
        "βήτα",
        "GetContainingSymbol",
        "missing",
    ];
    let mut oracle = Index::new(weights.clone()).expect("index");
    let mut rows = Vec::new();
    for i in 0..277 {
        let mut r = Record::new("ns", i.to_string(), words[pick(words.len())]);
        r.time = i % 4;
        for key in ["sig", "doc"] {
            if pick(4) != 0 {
                r.fields.insert(key.into(), words[pick(words.len())].into());
            }
        }
        r.fields.insert("lang".into(), ["go", "rs"][pick(2)].into());
        oracle.upsert(r.clone()).expect("row");
        rows.push(r);
    }
    let hot = view(rows, weights)
        .configured(ResidentOptions {
            engines: vec![Engine::Terms, Engine::Trigram, Engine::Equality],
            ..options()
        })
        .expect("configured");
    for i in 0..90 {
        let mut q = match i % 6 {
            0 => Request::parse("HTTPClient -missing | Café").expect("syntax"),
            1 => Request::literal("HTTPClient Café"),
            2 => Request::literal("get_HTTP_client"),
            3 => Request::literal("clint"),
            _ => Request::literal(words[pick(words.len())]),
        };
        q.fuzzy = i % 6 == 3;
        q.highlight = true;
        q.offset = pick(8);
        q.distinct = pick(2) == 1;
        q.limit = 9;
        q.facets.insert("lang".into());
        q.select.insert("doc".into());
        if i % 3 != 0 {
            q.filter = serde_json::from_value(
                json!({"any":[{"eq":["lang","go"]},{"eq":["lang","other"]}]}),
            )
            .expect("filter");
        }
        let expected = to_value(oracle.search(&q, |_, _| true).expect("oracle")).expect("json");
        for union in [true, false] {
            let mut stats = Diagnostics::default();
            let got = hot
                .search_with(
                    &q,
                    &Selection {
                        union,
                        ..Selection::default()
                    },
                    Some(&mut stats),
                )
                .expect("plan");
            assert_eq!(to_value(got).expect("json"), expected, "iteration {i}");
            assert_eq!(stats.fields_tokenised, 0);
        }
    }
}

#[test]
fn vector_only_winner_survives_lexical_miss() {
    let mut row = Record::new("n", "1", "different");
    row.vectors.insert("v".into(), vec![1., 2.]);
    let hot = view(vec![row], Weights::default())
        .configured(options())
        .expect("configure");
    let q: Request = serde_json::from_value(
        json!({"text":"absent","vector":{"field":"v","values":[1,2],"metric":"dot"}}),
    )
    .expect("query");
    assert_eq!(hot.search(&q).expect("search").hits[0].id, "1");
}

#[test]
fn refresh_retains_unchanged_analysis() {
    use indicis::{Changes, Database, FileStore, Options};
    let dir = tempfile::tempdir().expect("temp");
    let weights: Weights = serde_json::from_value(
        json!({"policy":{"text":{"kind":"text","analyzer":"identifier-1","highlight":true}}}),
    )
    .expect("weights");
    let rows = (0..4500)
        .map(|i| Record::new("n", i.to_string(), "HTTPClient"))
        .collect();
    let mut db = Database::import(
        FileStore::open(dir.path()).expect("store"),
        weights,
        Options::default(),
        rows,
    )
    .expect("db");
    let mut hot = db
        .resident(|_, _| true)
        .expect("view")
        .configured(ResidentOptions {
            trigram_fields: vec!["text".into()],
            engines: vec![Engine::Trigram, Engine::Terms],
            ..options()
        })
        .expect("configure");
    let prior = hot.clone();
    db.commit(
        1,
        Changes {
            records: vec![Record::new("n", "42", "ChangedName")],
            delete: vec![],
        },
    )
    .expect("commit");
    let reused = db.refresh(&mut hot, |_, id| id != "3").expect("refresh");
    assert!(reused > 0);
    let q = Request::literal("ChangedName");
    assert!(matches!(prior.search(&q), Err(Error::Cancelled)));
    let mut d = Diagnostics::default();
    let got = hot
        .search_with(&q, &Selection::default(), Some(&mut d))
        .expect("search");
    assert_eq!(got.total, 1);
    assert_eq!(d.chunks_reused, reused);
    assert_eq!(d.fields_tokenised, 0);
    assert!(d.prepared_fields > 0);
    assert_eq!(
        hot.search(&Request::literal("HTTPClient"))
            .expect("search")
            .total,
        4498
    );
    db.compact(2).expect("compact");
    db.refresh(&mut hot, |_, id| id != "3")
        .expect("refresh compact");
    assert_eq!(hot.search(&q).expect("new").total, 1);
    assert_eq!(
        hot.search(&Request::literal("HTTPClient"))
            .expect("old")
            .total,
        4498
    );
}

#[test]
fn literal_or_and_exclusions_cover_wide_profiles() {
    let weights: Weights = serde_json::from_value(json!({
        "fields":{"text":4,"other":3,"doc":2,"note":1}
    }))
    .expect("weights");
    let mut rows = Vec::new();
    let mut oracle = Index::new(weights.clone()).expect("index");
    for i in 0..128 {
        let mut row = Record::new(
            "n",
            i.to_string(),
            if i % 2 == 0 { "first" } else { "other" },
        );
        if i % 3 == 0 {
            row.fields.insert("other".into(), "second".into());
        }
        if i % 5 == 0 {
            row.fields.insert("doc".into(), "third".into());
        }
        if i % 7 == 0 {
            row.fields.insert("note".into(), "forbidden".into());
        }
        row.tags.insert(
            "langs".into(),
            vec![if i % 4 == 0 { "go" } else { "rs" }.into()],
        );
        oracle.upsert(row.clone()).expect("upsert");
        rows.push(row);
    }
    let hot = view(rows, weights)
        .configured(options())
        .expect("configure");
    for expression in [
        "first second -forbidden | third",
        "first | x",
        "-third",
        "^first second$",
    ] {
        let mut q = Request::parse(expression).expect("syntax");
        q.filter = serde_json::from_value(
            json!({"all":[{"eq":["langs","go"]},{"not":{"eq":["note","forbidden"]}}]}),
        )
        .expect("filter");
        let mut stats = Diagnostics::default();
        let got = hot
            .search_with(&q, &Selection::default(), Some(&mut stats))
            .expect("plan");
        assert_eq!(
            to_value(got).expect("json"),
            to_value(oracle.search(&q, |_, _| true).expect("oracle")).expect("json")
        );
        assert!(stats.rows_visited <= 32);
        if expression.starts_with("first second") {
            assert!(stats.rows_visited < 32);
            assert_eq!(stats.engines, options().engines);
        }
    }
}

#[test]
fn adaptive_chunks_match_exhaustive_results() {
    let weights = Weights::default();
    let mut oracle = Index::new(weights.clone()).expect("oracle");
    let rows = (0..256)
        .map(|i| {
            let mut r = Record::new(
                "n",
                i.to_string(),
                match i {
                    0 => "common rare",
                    1..=100 => "common medium",
                    _ => "common",
                },
            );
            r.fields
                .insert("lang".into(), if i == 1 { "go" } else { "rs" }.into());
            r.vectors.insert("v".into(), vec![1., 2.]);
            oracle.upsert(r.clone()).expect("row");
            r
        })
        .collect();
    let hot = view(rows, weights)
        .configured(options())
        .expect("configure");
    for (query, strategy, visited) in [
        (json!({"text":"rare"}), "sparse", 1),
        (json!({"text":"missing"}), "sparse", 0),
        (json!({"text":"medium"}), "dense", 100),
        (json!({"text":"common"}), "scan", 256),
        (json!({"text":"id"}), "scan", 256),
        (json!({"text":"rare | missing","syntax":true}), "sparse", 1),
        (
            json!({"text":"common","filter":{"eq":["lang","go"]}}),
            "sparse",
            1,
        ),
        (
            json!({"text":"rare","vector":{"field":"v","values":[1,2],"metric":"dot"}}),
            "scan",
            256,
        ),
    ] {
        let q: Request = serde_json::from_value(query.clone()).expect("query");
        let expected = to_value(oracle.search(&q, |_, _| true).expect("oracle")).expect("json");
        let mut stats = Diagnostics::default();
        let auto = Selection::default();
        let got = hot
            .search_with(&q, &auto, Some(&mut stats))
            .expect("search");
        assert_eq!(to_value(got).expect("json"), expected, "{query}");
        assert_eq!(stats.rows_visited, visited, "{query}");
        let actual = to_value(stats).expect("stats");
        let explain = to_value(hot.explain(&q, &auto).expect("plan")).expect("stats");
        assert_eq!(actual["strategy"], strategy, "{query}");
        assert_eq!(explain["strategy"], strategy);
        assert_eq!(explain["estimated_rows"], visited);
        assert_eq!(
            actual["mask_positions_examined"],
            if strategy == "dense" { 256 } else { 0 }
        );
        if query == json!({"text":"common"}) {
            assert_eq!(actual["postings_read"], 0);
            assert!(
                actual["fallback"]
                    .as_array()
                    .expect("reasons")
                    .contains(&json!("broad"))
            );
            let mut forced = Diagnostics::default();
            let result = hot
                .search_with(
                    &q,
                    &Selection {
                        engines: vec![Engine::Trigram],
                        ..Selection::default()
                    },
                    Some(&mut forced),
                )
                .expect("forced");
            assert_eq!(to_value(result).expect("result"), expected);
            assert_eq!(forced.postings_read, 256);
        }
    }
}

#[test]
fn cancel_preparation_and_posting_traversal() {
    let raw = view(
        (0..200)
            .map(|i| Record::new("ns", i.to_string(), "alpha"))
            .collect(),
        Weights::default(),
    );
    let polls = std::cell::Cell::new(0);
    let stop = || {
        polls.set(polls.get() + 1);
        polls.get() >= 4
    };
    assert!(matches!(
        raw.configured_until(options(), stop),
        Err(Error::Cancelled)
    ));
    let hot = raw.configured(options()).expect("retry");
    polls.set(0);
    let mut stats = Diagnostics::default();
    assert!(matches!(
        hot.search_with_until(
            &Request::literal("alpha"),
            &Selection {
                engines: vec![Engine::Trigram],
                ..Selection::default()
            },
            Some(&mut stats),
            stop
        ),
        Err(Error::Cancelled)
    ));
    assert_eq!(stats.rows_visited, 0);
}

#[test]
fn field_trigrams_verify_uncovered_fields() {
    let weights: Weights =
        serde_json::from_value(json!({"fields":{"text":2,"sig":1,"doc":1}})).expect("weights");
    let mut rows = Vec::new();
    let count = if std::env::var_os("MEASURE").is_some() {
        5000
    } else {
        128
    };
    for i in 0..count {
        let mut r = Record::new(
            "n",
            i.to_string(),
            if i == 5 {
                "ContainingSymbol ééé"
            } else {
                "GetHTTPClient"
            },
        );
        r.fields.insert(
            "sig".into(),
            if i == 6 {
                "EntriesForAnalysis"
            } else {
                "func GetHTTPClient"
            }
            .into(),
        );
        r.fields.insert(
            "doc".into(),
            if i == 5 {
                "FileReference repairSearch"
            } else {
                "ordinary comment"
            }
            .into(),
        );
        rows.push(r);
    }
    let raw = view(rows, weights);
    for keys in [
        vec![],
        vec!["text"],
        vec!["text", "sig"],
        vec!["text", "sig", "doc"],
    ] {
        let hot = raw
            .configured(ResidentOptions {
                trigram_fields: keys.iter().map(ToString::to_string).collect(),
                engines: vec![Engine::Trigram],
                ..options()
            })
            .expect("view");
        for s in [
            "tainingSym",
            "triesForAna",
            "ileRefer",
            "pairSear",
            "é",
            "éé",
            "a",
            "tt",
            "Get",
            "GetHTTPClient",
            "Get triesForAna",
            "tainingSym pairSear",
            "ClientHTTP",
            "ééé",
            "GET",
        ] {
            let q = Request::literal(s);
            let mut stats = Diagnostics::default();
            let got = hot
                .search_with(&q, &Selection::default(), Some(&mut stats))
                .expect("hot");
            assert_eq!(
                to_value(&got).expect("query result"),
                to_value(raw.search(&q).expect("query result")).expect("query result"),
                "{keys:?} {s}"
            );
            if std::env::var_os("MEASURE").is_some() {
                let mut ns = Vec::new();
                for _ in 0..40 {
                    let start = std::time::Instant::now();
                    std::hint::black_box(hot.search(&q).expect("query result"));
                    ns.push(start.elapsed().as_nanos());
                }
                ns.sort_unstable();
                println!(
                    "{keys:?} {s} {} {} {} {}",
                    stats.index_bytes, stats.rows_visited, got.total, ns[37]
                );
            }
        }
    }
}

#[test]
fn token_postings_preserve_results() {
    let w=serde_json::from_value(json!({"fields":{"text":2,"sig":1,"doc":1},"policy":{"text":{"kind":"text","analyzer":"identifier-1"},"sig":{"kind":"text","analyzer":"identifier-1"},"doc":{"kind":"text"}}})).expect("weights");
    let mut rows = vec![];
    for i in 0..400 {
        let mut r = Record::new(
            "n",
            i.to_string(),
            if i == 1 { "GetHTTPClient" } else { "Ordinary" },
        );
        if i == 2 {
            r.fields.insert("sig".into(), "get_client client".into());
        }
        if i == 3 {
            r.fields.insert("doc".into(), "xclient".into());
        }
        rows.push(r);
    }
    let base = view(rows, w);
    let hot = base
        .configured(ResidentOptions {
            engines: vec![Engine::Terms],
            ..options()
        })
        .expect("configured");
    for text in [
        "client",
        "HTTPCl",
        "client client",
        "get client",
        "xcl",
        "missing",
        "or",
        "GET",
    ] {
        let q = Request::literal(text);
        let mut d = Diagnostics::default();
        let r = hot
            .search_with(&q, &Selection::default(), Some(&mut d))
            .expect("hot");
        assert_eq!(
            to_value(r).expect("result"),
            to_value(base.search(&q).expect("scan")).expect("result")
        );
        if text == "client" {
            assert_eq!(d.rows_visited, 3);
        }
    }
}

#[test]
#[ignore = "manual postings cost report"]
fn posting_cost() {
    let w = serde_json::from_value(
        json!({"policy":{"text":{"kind":"text","analyzer":"identifier-1"}}}),
    )
    .expect("weights");
    let raw = view(
        (0..5000)
            .map(|i| {
                Record::new(
                    "n",
                    i.to_string(),
                    if i == 0 {
                        "common medium rare"
                    } else if i % 10 == 0 {
                        "common medium"
                    } else {
                        "common"
                    },
                )
            })
            .collect(),
        w,
    );
    let t = std::time::Instant::now();
    let hot = raw
        .configured(ResidentOptions {
            engines: vec![Engine::Terms],
            prepare: false,
            ..options()
        })
        .expect("build");
    println!(
        "build_us {} postings {}",
        t.elapsed().as_micros(),
        hot.memory().postings
    );
    for (word, step) in [("rare", 5000), ("medium", 10), ("common", 1)] {
        let q = Request::literal(word);
        let mut stats = Diagnostics::default();
        let result = hot
            .search_with(&q, &Selection::default(), Some(&mut stats))
            .expect("search");
        assert_eq!(
            to_value(result).expect("result"),
            to_value(raw.search(&q).expect("scan")).expect("result")
        );
        let ids: Vec<u16> = (0..5000).step_by(step).collect();
        let gaps: Vec<u8> = ids
            .iter()
            .scan(0, |old, &id| {
                let gap = id - *old;
                *old = id;
                u8::try_from(gap).ok()
            })
            .collect();
        assert_eq!(ids.len(), gaps.len());
        let t = std::time::Instant::now();
        for _ in 0..1000 {
            std::hint::black_box(
                std::hint::black_box(&ids)
                    .iter()
                    .copied()
                    .fold(0, u16::wrapping_add),
            );
        }
        let raw_ns = t.elapsed().as_nanos() / 1000;
        let t = std::time::Instant::now();
        for _ in 0..1000 {
            std::hint::black_box(
                std::hint::black_box(&gaps)
                    .iter()
                    .scan(0u16, |id, &gap| {
                        *id += u16::from(gap);
                        Some(*id)
                    })
                    .fold(0, u16::wrapping_add),
            );
        }
        println!(
            "{word} {} {} {raw_ns} {}",
            stats.rows_visited,
            ids.len(),
            t.elapsed().as_nanos() / 1000
        );
    }
}

#[test]
fn abbreviation_explanations_bypass_literal_postings() -> Result<(), Box<dyn std::error::Error>> {
    let w = serde_json::from_value(
        json!({"policy":{"text":{"kind":"text","analyzer":"identifier-1","highlight":true}}}),
    )?;
    let raw = view(
        vec![
            Record::new("n", "a", "GetContainingSymbol"),
            Record::new("n", "b", "graphcacheStore"),
            Record::new("n", "c", "Other"),
        ],
        w,
    );
    let hot = raw.configured(ResidentOptions {
        engines: vec![Engine::Trigram, Engine::Terms],
        ..options()
    })?;
    let mut q = Request::literal("GCS");
    q.subsequence = true;
    q.explain = true;
    let auto = Selection::default();
    let hitlist = hot.search_with(&q, &auto, None)?;
    assert_eq!(hitlist.total, 2);
    let first = &hitlist.hits[0];
    assert_eq!(first.id, "a");
    let why = first.explanation.as_ref().expect("explanation");
    assert_eq!(why.fields, ["text"]);
    assert!(first.spans.is_empty());
    assert!((why.lexical - first.score).abs() < f64::EPSILON);
    assert_eq!(to_value(hitlist)?, to_value(raw.search(&q)?)?);
    for engine in [Engine::Terms, Engine::Trigram] {
        let force = Selection {
            engines: vec![engine],
            ..Selection::default()
        };
        assert!(matches!(hot.explain(&q, &force), Err(Error::Unavailable)));
        assert!(matches!(
            hot.search_with(&q, &force, None),
            Err(Error::Unavailable)
        ));
    }
    let mut prefix = Request::literal("Cont");
    prefix.explain = true;
    let terms = Selection {
        engines: vec![Engine::Terms],
        ..auto
    };
    let indexed = hot.search_with(&prefix, &terms, None)?;
    assert_eq!(indexed.total, 1);
    assert_eq!(to_value(indexed)?, to_value(raw.search(&prefix)?)?);
    Ok(())
}

#[test]
fn indexed_or_and_fuzzy_match_scan() {
    let w = serde_json::from_value(
        json!({"policy":{"text":{"kind":"text","analyzer":"identifier-1"}}}),
    )
    .expect("weights");
    let raw = view(
        (0..512)
            .map(|i| {
                Record::new(
                    "n",
                    i.to_string(),
                    match i {
                        0 => "antigravity",
                        1 => "observability",
                        2 => "antigravity forbidden",
                        _ => "ordinary",
                    },
                )
            })
            .collect(),
        w,
    );
    let hot = raw
        .configured(ResidentOptions {
            engines: vec![Engine::Trigram, Engine::Terms],
            ..options()
        })
        .expect("configured");
    for (text, fuzzy, engine) in [
        (
            r#""antigravity" | "observability" -forbidden"#,
            false,
            Engine::Terms,
        ),
        ("antigravtiy", true, Engine::Trigram),
        (
            "antigravtiy -forbidden | obzervability",
            true,
            Engine::Trigram,
        ),
        ("antigravtiy | or", true, Engine::Scan),
        ("^antigravity | ordinary$", false, Engine::Scan),
        (r#""antigravity forbidden" | missing"#, false, Engine::Scan),
    ] {
        let mut q = Request::parse(text).expect("expression");
        q.fuzzy = fuzzy;
        let mut d = Diagnostics::default();
        let selection = if engine == Engine::Scan {
            Selection::default()
        } else {
            Selection {
                engines: vec![engine],
                ..Selection::default()
            }
        };
        let got = hot.search_with(&q, &selection, Some(&mut d)).expect("hot");
        assert_eq!(
            to_value(got).expect("actual"),
            to_value(raw.search(&q).expect("scan")).expect("expected"),
            "{text}"
        );
        if engine != Engine::Scan {
            assert!(d.rows_visited <= 3, "{text}: {}", d.rows_visited);
        }
    }
}
