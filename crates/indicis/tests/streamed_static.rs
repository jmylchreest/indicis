//! Compare streamed collection publication with independently built compact snapshots.
#![cfg(feature = "static")]

use indicis::{
    Analyser, CompactOptions, Document, Error, PublicationOptions, Reader, Scoring,
    StaticCollection, StaticSettings,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

type Files = BTreeMap<String, Vec<u8>>;
type Fields = BTreeMap<String, String>;

fn doc(id: &str, body: &str) -> Document {
    Document {
        id: id.into(),
        title: "Planets".into(),
        url: format!("/{id}"),
        body: body.into(),
        meta: BTreeMap::from([("category".into(), "manual".into())]),
    }
}

fn spec(headings: &Value, labels: &Value) -> StaticCollection {
    let fields = |weight: u32| {
        json!({"type":"fields-v1","fields":[
            {"name":"page","source":"title","weight":weight},
            {"name":"heading","source":"custom","text":headings,"weight":2},
            {"name":"label","source":"custom","text":labels,"weight":1},
            {"name":"body","source":"body","weight":1}
        ]})
    };
    serde_json::from_value(json!({
        "engines":{"main":fields(2),"second":fields(4),"whole":{"type":"bm25-v1"}},
        "plans":{
            "default":{"engines":["main","second"],"fusion":"rrf-v1"},
            "pages":{"engines":["whole","main"],"fusion":"sum-v1","weights":[0.25,2]},
            "headings":{"engines":["main"]}
        }
    }))
    .expect("collection")
}

fn custom(heading: &str, label: &str) -> Fields {
    BTreeMap::from([
        ("heading".into(), heading.into()),
        ("label".into(), label.into()),
    ])
}

fn build(
    docs: impl IntoIterator<Item = Result<(Document, Fields), Error>>,
    options: &CompactOptions,
    settings: &StaticSettings,
    bm25f: &BTreeSet<String>,
) -> Result<Files, Error> {
    let scratch = tempfile::tempdir().expect("scratch");
    let mut files = Files::new();
    options.publish_paged_with_bm25f(
        docs,
        PublicationOptions::default(),
        Analyser::Simple,
        settings,
        &spec(&json!({}), &json!({})),
        scratch.path(),
        bm25f,
        |name, data| {
            assert!(!files.contains_key("manifest.json"));
            if let Some(old) = files.insert(name.to_owned(), data.to_vec()) {
                assert_eq!(old, data);
            }
            Ok(())
        },
    )?;
    assert_eq!(scratch.path().read_dir().expect("list").count(), 0);
    Ok(files)
}

#[test]
fn streamed_shares_projections_and_preserves_compact_rankings() -> Result<(), Error> {
    let options = CompactOptions {
        passages: true,
        inline_bytes: 1,
        scoring: BTreeMap::from([("second".into(), Scoring { k1: 1.6, b: 0.35 })]),
    };
    let settings = StaticSettings::default();
    let corpus = || {
        [
            doc("beta", "mars mars mercury"),
            doc("alpha", &format!("{}lateword", "word ".repeat(400))),
            doc("empty", ""),
        ]
    };
    let stream = || {
        corpus()
            .into_iter()
            .zip([custom("Moon", "Blue"), custom("Mars", ""), custom("", "")])
            .map(Ok)
    };
    for bm25f in [BTreeSet::new(), BTreeSet::from(["main".to_owned()])] {
        let mut compact = Files::new();
        let reference = spec(
            &json!({"alpha":"Mars","beta":"Moon","empty":""}),
            &json!({"alpha":"","beta":"Blue","empty":""}),
        );
        options.publish_with_bm25f(
            &corpus(),
            PublicationOptions::default(),
            Analyser::Simple,
            &settings,
            &reference,
            &bm25f,
            |name, data| {
                compact.insert(name.to_owned(), data.to_vec());
                Ok(())
            },
        )?;
        let streamed = build(stream(), &options, &settings, &bm25f)?;
        assert_eq!(
            streamed,
            build(stream().rev(), &options, &settings, &bm25f)?
        );
        let root: Value = serde_json::from_slice(&streamed["manifest.json"]).expect("v5");
        assert_eq!(root["v"], 5);
        assert_eq!(root["docCount"], 3);
        assert_eq!(
            root["projections"].as_array().expect("projections").len(),
            5
        );
        let original: Value = serde_json::from_slice(&compact["manifest.json"]).expect("v3");
        for key in ["analyzer", "plans", "engines"] {
            assert_eq!(root[key], original[key], "{key}");
        }
        for (a, b) in root["projections"]
            .as_array()
            .expect("pages")
            .iter()
            .zip(original["projections"].as_array().expect("compact"))
        {
            assert_eq!(a["avgdl"], b["avgdl"]);
        }
        for (path, data) in &compact {
            if path.starts_with("passage/") || path.starts_with("fragment/") {
                assert_eq!(streamed.get(path), Some(data));
            }
        }
        let v3 = Reader::open(|path| Ok(compact[path].as_slice()))?;
        let v5 = Reader::open(|path| Ok(streamed[path].as_slice()))?;
        for plan in ["default", "pages", "headings"] {
            for q in [
                "plan mars",
                "mar",
                "mars mars",
                "mars moon",
                "blue",
                "latetord",
                "late",
                "absent",
            ] {
                for fuzzy in [false, true] {
                    let expected = v3.search_plan(q, 10, fuzzy, plan)?;
                    let got = v5.search_plan(q, 10, fuzzy, plan)?;
                    assert_eq!(json!(got), json!(expected), "{q} {plan} {fuzzy}");
                }
            }
        }
    }
    Ok(())
}

#[test]
fn streamed_rejects_invalid_rows_without_publishing() {
    let scratch = tempfile::tempdir().expect("scratch");
    let run = |docs, collection: &StaticCollection, fail| {
        let result = CompactOptions::default().publish_paged(
            docs,
            PublicationOptions::default(),
            Analyser::Simple,
            &StaticSettings::default(),
            collection,
            scratch.path(),
            |name, _| {
                assert_ne!(name, "manifest.json");
                if fail && name.starts_with("index/") {
                    return Err(Error::Unavailable);
                }
                Ok(())
            },
        );
        assert_eq!(scratch.path().read_dir().expect("list").count(), 0);
        result
    };
    let config = spec(&json!({}), &json!({}));
    let valid = || Ok((doc("a", "text"), custom("", "")));
    let mut unknown = custom("", "");
    unknown.insert("unknown".into(), "value".into());
    assert_eq!(
        run(vec![Ok((doc("a", ""), Fields::new()))], &config, false),
        Err(Error::Invalid)
    );
    assert_eq!(
        run(vec![Ok((doc("a", ""), unknown))], &config, false),
        Err(Error::Invalid)
    );
    assert_eq!(
        run(vec![valid(), valid()], &config, false),
        Err(Error::Invalid)
    );
    assert_eq!(
        run(vec![valid(), Err(Error::Cancelled)], &config, false),
        Err(Error::Cancelled)
    );
    assert_eq!(run(vec![valid()], &config, true), Err(Error::Unavailable));
    assert_eq!(
        run(
            vec![valid()],
            &spec(&json!({"a":"preloaded"}), &json!({})),
            false
        ),
        Err(Error::Invalid)
    );
    let mut equality = spec(&json!({}), &json!({}));
    equality.equality.push("category".into());
    assert_eq!(run(vec![valid()], &equality, false), Err(Error::Invalid));
}

#[test]
fn streamed_large_body_still_ranks_without_a_passage() -> Result<(), Error> {
    let options = CompactOptions {
        passages: true,
        ..CompactOptions::default()
    };
    let input = || {
        [Ok((
            doc(
                "big",
                &format!("{}{}trailing", "word ".repeat(400), " ".repeat(1 << 20)),
            ),
            custom("", ""),
        ))]
    };
    assert!(matches!(
        build(
            input(),
            &options,
            &StaticSettings::default(),
            &BTreeSet::new()
        ),
        Err(Error::Limit)
    ));
    let files = build(
        input(),
        &options,
        &StaticSettings {
            allow_large: true,
            ..StaticSettings::default()
        },
        &BTreeSet::new(),
    )?;
    assert!(!files.keys().any(|p| p.starts_with("passage/")));
    let reader = Reader::open(|p| Ok(files[p].as_slice()))?;
    assert_eq!(reader.query("trailing", 1, "pages")?[0].id, "big");
    Ok(())
}

#[test]
fn streamed_empty_collection_and_empty_projections() -> Result<(), Error> {
    for count in [0, 1] {
        let files = build(
            (0..count).map(|_| {
                let mut record = doc("empty", "");
                record.title.clear();
                Ok((record, custom("", "")))
            }),
            &CompactOptions::default(),
            &StaticSettings::default(),
            &BTreeSet::from(["main".into()]),
        )?;
        let root: Value = serde_json::from_slice(&files["manifest.json"]).expect("v5");
        assert_eq!(root["documents"].is_null(), count == 0);
        for index in root["projections"].as_array().expect("projections") {
            assert_eq!(index, &json!({"avgdl":0.0,"terms":null,"grams":null}));
        }
        let reader = Reader::open(|p| Ok(files[p].as_slice()))?;
        assert_eq!(reader.document_count(), count);
        assert!(reader.query("missing", 10, "default")?.is_empty());
    }
    Ok(())
}

#[test]
fn streamed_scratch_io_failure_aborts_publication() {
    let scratch = tempfile::tempdir().expect("scratch");
    let result = CompactOptions::default().publish_paged(
        [Ok((doc("a", "text"), custom("", "")))],
        PublicationOptions::default(),
        Analyser::Simple,
        &StaticSettings::default(),
        &spec(&json!({}), &json!({})),
        &scratch.path().join("missing"),
        |name, _| {
            assert_ne!(name, "manifest.json");
            Ok(())
        },
    );
    assert_eq!(result, Err(Error::Unavailable));
}

#[test]
fn streamed_token_boundaries_follow_each_static_profile() -> Result<(), Error> {
    let scratch = tempfile::tempdir().expect("scratch");
    let body = format!(
        "{}HTTPClient，Straße；Cafe\u{301}—東京、Été!{}",
        "a,".repeat(32_766),
        "z、".repeat(4_096)
    );
    let options = CompactOptions::default();
    let settings = StaticSettings::default();
    for profile in [
        Analyser::Simple,
        Analyser::Identifier,
        Analyser::Simple2,
        Analyser::Simple2Full,
    ] {
        let mut files = Files::new();
        options.publish_paged(
            [Ok((doc("p", &body), custom("", "")))],
            PublicationOptions::default(),
            profile,
            &settings,
            &spec(&json!({}), &json!({})),
            scratch.path(),
            |name, data| {
                files.insert(name.to_owned(), data.to_vec());
                Ok(())
            },
        )?;
        let manifest: Value = serde_json::from_slice(&files["manifest.json"]).expect("v5");
        let slot = manifest["engines"]["main"]["fields"][3]["index"]
            .as_u64()
            .expect("body");
        let index = &manifest["projections"][usize::try_from(slot).expect("slot")];
        let file = |name: &str| {
            let tree = &index[name];
            assert_eq!(tree["height"], 0);
            let bytes = &files[tree["file"].as_str().expect("file")];
            let rows: Vec<(String, String, u32, u32)> =
                serde_json::from_reader(flate2::read::GzDecoder::new(bytes.as_slice()))
                    .expect("leaf");
            rows
        };
        let mut expected = BTreeMap::from([("a", 32_766), ("z", 4096), ("東京", 1), ("été", 1)]);
        if profile == Analyser::Identifier {
            expected.insert("http", 1);
            expected.insert("client", 1);
        } else {
            expected.insert("httpclient", 1);
        }
        expected.insert(
            if profile == Analyser::Simple2Full {
                "strasse"
            } else {
                "straße"
            },
            1,
        );
        expected.insert(
            if matches!(profile, Analyser::Simple2 | Analyser::Simple2Full) {
                "café"
            } else {
                "cafe"
            },
            1,
        );
        let length = expected.values().sum::<u32>();
        let mut grams = BTreeSet::new();
        for &word in expected.keys() {
            let padded = format!("${word}$").chars().collect::<Vec<_>>();
            for gram in padded.windows(3) {
                grams.insert((gram.iter().collect::<String>(), word.to_owned(), 0, 0));
            }
        }
        let terms: Vec<_> = expected
            .into_iter()
            .map(|(term, n)| (term.to_owned(), "p".to_owned(), n, length))
            .collect();
        assert_eq!(file("terms"), terms);
        assert_eq!(file("grams"), grams.into_iter().collect::<Vec<_>>());
    }
    Ok(())
}

#[test]
fn paged_rejects_amplified_trigrams_and_postings() {
    let scratch = tempfile::tempdir().expect("scratch");
    let settings = StaticSettings::default();
    let options = CompactOptions::default();
    let publish = |doc: Document, fuzzy, collection| {
        let opts = PublicationOptions {
            fuzzy,
            ..PublicationOptions::default()
        };
        let mut manifest = false;
        let sink = |name: &str, _: &[u8]| {
            manifest |= name == "manifest.json";
            Ok(())
        };
        let result = if collection {
            options.publish_paged(
                [Ok((doc, custom("", "")))],
                opts,
                Analyser::Simple,
                &settings,
                &spec(&json!({}), &json!({})),
                scratch.path(),
                sink,
            )
        } else {
            indicis::publish_paged(
                [Ok(doc)],
                opts,
                Analyser::Simple,
                false,
                &settings,
                scratch.path(),
                sink,
            )
        };
        assert_eq!(manifest, result.is_ok());
        assert_eq!(scratch.path().read_dir().expect("list").count(), 0);
        result
    };
    let digits = (10_000..30_000).map(|i| i.to_string()).collect::<String>();
    let terms = (0..70).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    for collection in [false, true] {
        assert_eq!(
            publish(doc("p", &digits), true, collection),
            Err(Error::Limit)
        );
        assert_eq!(publish(doc("p", &digits), false, collection), Ok(()));
        let mut page = doc("p", &terms);
        page.id = "x".repeat(1 << 20);
        assert_eq!(publish(page, false, collection), Err(Error::Limit));
    }
}
