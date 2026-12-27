//! Upstream reference and application contracts.
use indicis::{Analyser, Filter, Index, Order, Reader, Record, Request};
use serde_json::Value;
use std::fs;

#[test]
fn reference() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/colophon");
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("colophon/analyzer.json")).expect("cases");
    for case in cases {
        assert_eq!(
            serde_json::json!(
                Analyser::Simple
                    .tokens(case["in"].as_str().expect("input"))
                    .iter()
                    .map(|t| &t.term)
                    .collect::<Vec<_>>()
            ),
            case["out"]
        );
    }
    for name in ["fixture", "unicode", "casing"] {
        let dir = root.join(name);
        let reader = Reader::open(|p| fs::File::open(dir.join(p))).expect("manifest");
        let manifest: Value =
            serde_json::from_slice(&fs::read(dir.join("manifest.json")).expect("read"))
                .expect("manifest");
        let docs: Vec<_> = manifest["docs"]
            .as_object()
            .expect("docs")
            .iter()
            .map(|(id, doc)| {
                let card: indicis::Card = serde_json::from_slice(
                    &fs::read(dir.join(doc["frag"].as_str().expect("file"))).expect("read"),
                )
                .expect("card");
                indicis::Document {
                    id: id.clone(),
                    title: card.title,
                    url: card.url,
                    body: card.excerpt,
                    meta: card.meta,
                }
            })
            .collect();
        let mut objects = std::collections::BTreeMap::new();
        indicis::write_colophon(&docs, true, |name, data| {
            assert!(objects.insert(name.to_owned(), data.to_vec()).is_none());
            Ok(())
        })
        .expect("publish");
        let rebuilt = Reader::open(|p| Ok(objects[p].as_slice())).expect("reopen");
        let queries: Value =
            serde_json::from_reader(fs::File::open(dir.join("expected.json")).expect("fixture"))
                .expect("json");
        for (q, want) in queries.as_object().expect("queries") {
            for hits in [
                rebuilt.search(q, 100, true).expect("rebuilt"),
                reader.search(q, 100, true).expect("search"),
            ] {
                let expected = want.as_array().expect("array");
                assert_eq!(hits.len(), expected.len(), "{q}");
                for (h, e) in hits.iter().zip(expected) {
                    assert_eq!(h.id, e["id"], "{q}");
                    assert_eq!(h.card.title, e["title"]);
                    assert_eq!(h.card.url, e["url"]);
                    assert!((h.score - e["score"].as_f64().expect("score")).abs() < 1e-9);
                }
            }
        }
    }
}
#[test]
fn history() {
    let data: Value = serde_json::from_str(include_str!("history-cases.json")).expect("history");
    let mut index = Index::default();
    let mut records = Vec::new();
    for row in data["events"].as_array().expect("events") {
        let (id, time, writer, exit, command): (String, i64, String, i64, String) =
            serde_json::from_value(row.clone()).expect("row");
        let mut r = Record::new(writer, id, command);
        r.time = time;
        r.numbers.insert("exit".into(), exit);
        records.push(r.clone());
        index.upsert(r).expect("event");
    }
    let tmp = tempfile::tempdir().expect("dir");
    let mut db = indicis::Database::import(
        indicis::FileStore::open(tmp.path()).expect("store"),
        indicis::Weights::default(),
        indicis::Options::default(),
        records,
    )
    .expect("import");
    for case in data["cases"].as_array().expect("cases") {
        let mut req = Request::literal(case["q"].as_str().expect("q"));
        req.order = Order::Recent;
        req.distinct = true;
        if case["success_only"] == true {
            req.filter = Filter::Range("exit".into(), 0, 0);
        }
        if let Some(n) = case["limit"].as_u64() {
            req.limit = usize::try_from(n).expect("limit");
        }
        let allow = |ns: &str, id: &str| {
            case["writers"]
                .as_array()
                .is_none_or(|a| a.iter().any(|v| v == ns))
                && !case["hidden"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == id))
        };
        let out = index.search(&req, allow).expect("query");
        let page = db.search(&req, allow).expect("durable");
        assert_eq!(
            serde_json::to_value(page.hits).expect("json"),
            serde_json::to_value(&out.hits).expect("json")
        );
        assert_eq!(
            serde_json::json!(out.hits.iter().map(|h| &h.id).collect::<Vec<_>>()),
            case["want"]
        );
    }
}

#[test]
fn hybrid_and_snapshots() {
    use indicis::{Error, Metric, Vector, Weights};
    let mut db = Index::new(Weights::default()).expect("weights");
    for (id, text, v, n) in [
        ("a", "reset key", [0., 1.], 4),
        ("b", "rotate credential", [1., 0.], 10),
        ("c", "key", [1., 0.], 100),
    ] {
        let mut row = Record::new("docs", id, text);
        row.vectors.insert("v".into(), v.to_vec());
        row.numbers.insert("ms".into(), n);
        db.upsert(row).expect("write");
    }
    let mut req = Request::literal("key");
    req.vector = Some(Vector {
        field: "v".into(),
        values: vec![1., 0.],
        metric: Metric::Cosine,
    });
    req.stats = Some("ms".into());
    req.limit = 1;
    let out = db.search(&req, |_, id| id != "c").expect("query");
    assert_eq!(out.total, 2);
    assert_eq!(out.summary.expect("summary").sum, 14);
    assert_eq!(out.hits.len(), 1);
    assert!(out.hits[0].score.is_finite());
    let snap = db.clone();
    db.purge("docs", "a");
    assert!(matches!(
        snap.search(&req, |_, _| true),
        Err(Error::Cancelled)
    ));
    req.text.clear();
    let out = db.search(&req, |_, id| id != "c").expect("vector");
    assert_eq!(out.hits[0].id, "b");
}

#[test]
fn syntax() {
    let mut db = Index::default();
    for (id, text) in [
        ("a", "git log --all"),
        ("b", "git log --stat"),
        ("c", "docker ps"),
        ("d", "echo git log"),
    ] {
        db.upsert(Record::new("host", id, text)).expect("insert");
    }
    let q = Request::parse(r#"^"git log" -stat | ps$"#).expect("syntax");
    assert_eq!(db.search(&q, |_, _| true).expect("query").total, 2);
    assert!(Request::parse("\"bad").is_err());
}

#[test]
fn lazy_and_confined() {
    use std::io::Cursor;
    let manifest = include_str!("colophon/fixture/manifest.json");
    for path in ["../escape", "/absolute", "bad\\\\name", "a://evil"] {
        let bad = manifest.replace("fragment/0ebecae599b769a5.json", path);
        assert!(Reader::open(|_| Ok(Cursor::new(bad.as_bytes()))).is_err());
    }
    let reader = Reader::open(|p| {
        assert!(matches!(
            p,
            "manifest.json" | "index/245f6da509ad980a.json.gz" | "fragment/cbecb8df16c160a1.json"
        ));
        fs::File::open(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/colophon/fixture")
                .join(p),
        )
    })
    .expect("manifest");
    assert_eq!(
        reader.posting_files("RUST ru").expect("routes"),
        ["index/245f6da509ad980a.json.gz"]
    );
    assert_eq!(reader.search("rust", 1, true).expect("query").len(), 1);
}

#[test]
fn recent_matches_scan() {
    let mut db = Index::default();
    for i in 0..2048 {
        let mut r = Record::new(
            format!("n{}", i % 7),
            i.to_string(),
            format!("git log {}", i % 79),
        );
        r.time = (i * 37) % 59;
        db.upsert(r).expect("insert");
    }
    db.lock("n3").expect("lock");
    db.purge("n0", "0");
    db.upsert(Record::new("n1", "1", "new")).expect("replace");
    for distinct in [false, true] {
        for text in ["git", "log 4", "git 7", "missing", "new", ""] {
            let mut q = Request::literal(text);
            q.offset = 1;
            q.limit = 11;
            q.distinct = distinct;
            q.order = Order::Recent;
            let allow = |ns: &str, id: &str| ns != "n4" && !id.ends_with('6');
            let expected = db.search(&q, allow).expect("scan");
            let page = db.recent(&q, allow, || false).expect("fast");
            assert_eq!(
                page.iter().map(|r| &r.id).collect::<Vec<_>>(),
                expected.hits.iter().map(|r| &r.id).collect::<Vec<_>>()
            );
        }
    }
}
#[test]
fn reject_bad_requests() {
    use indicis::Error;
    let mut db = Index::default();
    db.upsert(Record::new("a", "one", "hello")).expect("record");
    let q = Request::literal("hello");
    assert!(matches!(
        db.search_until(&q, |_, _| true, || true),
        Err(Error::Cancelled)
    ));
    assert!(Request::parse("a |").is_err());
    let invalid = serde_json::from_str::<Request>(r#"{"limit":1,"filter":{"range":["time",5,2]}}"#)
        .expect("input");
    assert!(db.search(&invalid, |_, _| true).is_err());
    let mut bad = Record::new("a", "two", "secret");
    bad.vectors.insert("v".into(), vec![f32::NAN]);
    assert!(db.upsert(bad).is_err());
}
#[cfg(feature = "secrets")]
#[test]
fn fail_closed() {
    let mut db = Index::default();
    assert_eq!(
        db.checked_upsert(Record::new("a", "b", "sensitive"), &indicis::secrets::Noop),
        Err(indicis::Error::Blocked)
    );
    assert_eq!(
        db.search(&Request::default(), |_, _| true)
            .expect("read")
            .total,
        0
    );
}

#[test]
fn replicated_sources() {
    use indicis::{Error, Kind, Schema};
    let mut db = Index::default();
    let mut schema = Schema::default();
    schema.fields.insert("path".into(), Kind::Path);
    schema.fields.insert("embedding".into(), Kind::Vector(2));
    let mut r = Record::new("host", "a", "git");
    r.fields.insert("path".into(), "/work".into());
    db.install("host", 4, &schema, vec![r])
        .expect("authorised snapshot");
    assert!(db.install("host", 3, &schema, vec![]).is_err());
    let mut r = Record::new("host", "b", "bad");
    r.vectors.insert("embedding".into(), vec![1.]);
    assert!(db.install("host", 5, &schema, vec![r]).is_err());
    assert!(
        db.install("host", 5, &schema, vec![Record::new("other", "b", "bad")])
            .is_err()
    );
    assert!(db.upsert(Record::new("host", "b", "bad")).is_err());
    let mut req = Request::literal("git");
    req.minimum_revisions.insert("host".into(), 4);
    assert_eq!(db.search(&req, |_, _| true).expect("fresh").total, 1);
    req.minimum_revisions.insert("host".into(), 5);
    assert!(matches!(
        db.search(&req, |_, _| true),
        Err(Error::Unavailable)
    ));
    db.lock("host").expect("lock");
    assert!(db.install("host", 3, &schema, vec![]).is_err());
    assert_eq!(
        db.search(&Request::default(), |_, _| true)
            .expect("locked")
            .total,
        0
    );
}

#[test]
fn analysers_and_weights() {
    let tokens = Analyser::Identifier.tokens("HTTPClient_Ünicode42");
    assert_eq!(
        tokens.iter().map(|v| v.term.as_str()).collect::<Vec<_>>(),
        ["http", "client", "ünicode42"]
    );
    assert_eq!(
        &"HTTPClient_Ünicode42"[tokens[2].start..tokens[2].end],
        "Ünicode42"
    );
    let mut w = indicis::Weights::default();
    w.fields.insert("title".into(), 8.);
    let mut db = Index::new(w).expect("client");
    let mut r = Record::new("docs", "b", "body");
    r.fields.insert("title".into(), "rust".into());
    db.upsert(r).expect("doc");
    db.upsert(Record::new("docs", "a", "rust")).expect("doc");
    assert_eq!(
        db.search(&Request::literal("rust"), |_, _| true)
            .expect("page")
            .hits[0]
            .id,
        "b"
    );
}

#[test]
fn hostile_static_inputs() {
    use std::io::Cursor;
    let manifest = include_str!("colophon/fixture/manifest.json");
    for input in [
        manifest.replace("simple-1", "unknown"),
        manifest.replace("\"v\":1", "\"v\":3"),
        manifest.replace("\"docCount\":6", "\"docCount\":1"),
    ] {
        assert!(Reader::open(|_| Ok(Cursor::new(input.as_bytes()))).is_err());
    }
    let reader = Reader::open(|key| {
        Ok(Cursor::new(if key == "manifest.json" {
            manifest.as_bytes()
        } else {
            b"bad gzip"
        }))
    })
    .expect("manifest");
    assert!(reader.search("rust", 1, false).is_err());
    assert!(reader.search(&"a".repeat(4097), 1, false).is_err());
    for term in ["a".repeat(129), "λ".repeat(129)] {
        assert!(matches!(
            reader.search_terms([term.as_str()], 1, true),
            Err(indicis::Error::Limit)
        ));
    }
    assert!(matches!(
        reader.search_terms(std::iter::repeat("rust"), 1, true),
        Err(indicis::Error::Limit)
    ));
    assert!(reader.search("   ", 1, false).expect("empty").is_empty());
}

#[test]
fn vector_metrics_and_filters() {
    use indicis::{Metric, Vector};
    let mut db = Index::default();
    for (id, v, k) in [
        ("a", vec![2., 1.], "blue"),
        ("b", vec![1., 0.], "blue"),
        ("c", vec![5., 0.], "red"),
    ] {
        let mut r = Record::new("docs", id, "doc");
        r.fields.insert("colour".into(), k.into());
        r.vectors.insert("v".into(), v);
        db.upsert(r).expect("insert");
    }
    for (metric, id) in [(Metric::L2, "b"), (Metric::Cosine, "b"), (Metric::Dot, "a")] {
        let mut req = Request::default();
        req.vector = Some(Vector {
            field: "v".into(),
            values: vec![1., 0.],
            metric,
        });
        req.filter = Filter::All(vec![
            Filter::Exists("v".into()),
            Filter::Not(Box::new(Filter::Eq("colour".into(), "red".into()))),
        ]);
        req.group = Some("colour".into());
        req.limit = 1;
        let page = db.search(&req, |_, _| true).expect("filtered");
        assert_eq!(page.hits[0].id, id);
        assert_eq!(page.groups["blue"], 2);
        assert!(!page.groups.contains_key("red"));
    }
}

#[test]
fn insensitive_reanalysis() {
    let mut db = Index::default();
    db.upsert(Record::new("n", "a", "HTTPServer::new"))
        .expect("record");
    let mut q = Request::literal("http_server");
    q.analyser = Some(Analyser::Identifier);
    assert_eq!(db.search(&q, |_, _| true).expect("result").total, 1);
}

#[test]
fn public_snippets_and_named_manifests() {
    use indicis::{Document, PublicationOptions, write_colophon_with};
    let doc = Document {
        id: "doc".into(),
        title: "title".into(),
        url: "/doc".into(),
        body: format!("  hello\t  world\n{}", "東".repeat(1600)),
        meta: std::collections::BTreeMap::default(),
    };
    let mut files = std::collections::BTreeMap::new();
    let opts = PublicationOptions {
        manifest: "site-1.json",
        fuzzy: false,
    };
    write_colophon_with(std::slice::from_ref(&doc), opts, |path, data| {
        files.insert(path.to_owned(), data.to_vec());
        Ok(())
    })
    .expect("publish");
    assert!(
        !files
            .keys()
            .any(|k| k.starts_with("trigram/") || k == "manifest.json")
    );
    let reader =
        Reader::open_manifest(|path| Ok(std::io::Cursor::new(&files[path])), opts.manifest)
            .expect("open");
    let found = reader.search("hello", 1, true).expect("query");
    let card = &found[0].card;
    assert_eq!(card.excerpt, "hello world…");
    assert_eq!(
        card.text,
        Some(format!("hello world {}", "東".repeat(1488)))
    );
    for name in [
        "../x.json",
        "nested/m.json",
        "",
        "manifest.js",
        "/file.json",
    ] {
        assert!(
            PublicationOptions {
                manifest: name,
                ..Default::default()
            }
            .validate()
            .is_err()
        );
    }
}

#[test]
fn optional_preview_text() {
    for suffix in ["", r#","text":null"#] {
        let json = format!(r#"{{"url":"/","title":"Guide","excerpt":"Preview"{suffix}}}"#);
        let card: indicis::Card = serde_json::from_str(&json).expect("optional text");
        assert_eq!(card.text.as_deref().unwrap_or(&card.excerpt), "Preview");
    }
}

#[test]
fn unicode17_profiles() {
    let cases: Vec<(String, Vec<String>, Vec<String>)> =
        serde_json::from_str(include_str!("unicode17.json")).expect("vectors");
    for (input, simple, full) in cases {
        for (profile, expected) in [(Analyser::Simple2, simple), (Analyser::Simple2Full, full)] {
            let tokens = profile.tokens(&input);
            assert_eq!(
                tokens.iter().map(|t| &t.term).collect::<Vec<_>>(),
                expected.iter().collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn original_unicode17_offsets() {
    let source = "🎈 Straße cafe\u{301} ΜΈΣΟΣ";
    let mut db = Index::default();
    db.upsert(Record::new("a", "1", source)).expect("write");
    for (query, matched) in [
        ("strass", "Straße"),
        ("café", "cafe\u{301}"),
        ("μέσος", "ΜΈΣΟΣ"),
        (r#""café μέσος""#, "cafe\u{301} ΜΈΣΟΣ"),
    ] {
        let mut q = Request::parse(query).expect("syntax");
        q.analyser = Some(Analyser::Simple2Full);
        q.highlight = true;
        let result = db.search(&q, |_, _| true).expect("search");
        let span = &result.hits[0].spans[0];
        assert_eq!(&source[span.start..span.end], matched);
    }
}

#[test]
fn record_widths_do_not_truncate_or_advance_on_failure() {
    for delta in [-1, 0, 1] {
        let size = |n: usize| n.saturating_add_signed(delta);
        for kind in 0..6 {
            let mut row = Record::new("ns", "1", "x");
            match kind {
                0 => row.id = "i".repeat(size(1024)),
                1 => row.namespace = "n".repeat(size(256)),
                2 => row.text = "x".repeat(size(1 << 20)),
                3 => {
                    row.fields = (0..size(256))
                        .map(|i| (format!("f{i}"), String::new()))
                        .collect();
                }
                4 => {
                    row.metrics.insert("m".into(), vec![0; size(4096)]);
                }
                _ => {
                    row.vectors.insert("v".into(), vec![1.; size(16384)]);
                }
            }
            let mut index = Index::default();
            assert!(index.current(0));
            let result = index.upsert(row);
            assert_eq!(result.is_ok(), delta <= 0, "kind {kind} delta {delta}");
            assert!(index.current(u64::from(delta <= 0)));
        }
    }
}
