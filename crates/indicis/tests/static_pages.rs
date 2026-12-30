//! Compare v4 against the same corpus published by the original v1 path.
use indicis::{
    Analyser, Document, Error, PublicationOptions, Reader, StaticSettings, publish_paged,
    publish_static,
};
use std::{cell::RefCell, collections::BTreeMap, io};

type Files = BTreeMap<String, Vec<u8>>;
fn doc(id: impl Into<String>, body: &str) -> Document {
    Document {
        id: id.into(),
        body: body.into(),
        title: String::new(),
        url: "/".into(),
        meta: BTreeMap::new(),
    }
}
fn build(docs: Vec<Document>, analyser: Analyser) -> Result<Files, Error> {
    let scratch = tempfile::tempdir().expect("scratch");
    let mut files = Files::new();
    publish_paged(
        docs.into_iter().map(Ok),
        PublicationOptions::default(),
        analyser,
        true,
        &StaticSettings::default(),
        scratch.path(),
        |path, data| {
            assert!(!files.contains_key("manifest.json"));
            if let Some(old) = files.insert(path.into(), data.to_vec()) {
                assert_eq!(old, data);
            }
            Ok(())
        },
    )?;
    assert_eq!(scratch.path().read_dir().expect("list").count(), 0);
    Ok(files)
}

#[test]
fn ordered_scores_fuzzy_passages_and_reuse() -> Result<(), Error> {
    for analyser in [
        Analyser::Simple,
        Analyser::Simple2,
        Analyser::Identifier,
        Analyser::Simple2Full,
    ] {
        let corpus = || {
            vec![
                doc("α", "hello world"),
                doc("b", "hello hello"),
                doc("a", "hello world"),
                doc("c", &format!("{} lateNeedle", "word ".repeat(400))),
                doc("empty", ""),
            ]
        };
        let mut old = Files::new();
        publish_static(
            &corpus(),
            PublicationOptions::default(),
            analyser,
            true,
            |name, data| {
                old.insert(name.into(), data.to_vec());
                Ok(())
            },
        )?;
        let files = build(corpus(), analyser)?;
        let mut reversed = corpus();
        reversed.reverse();
        assert_eq!(files, build(reversed, analyser)?);
        for (path, bytes) in &old {
            if path.starts_with("passage/") || path.starts_with("fragment/") {
                assert_eq!(files.get(path), Some(bytes));
            }
        }
        let v1 = Reader::open(|name| Ok(old[name].as_slice()))?;
        let v4 = Reader::open(|name| Ok(files[name].as_slice()))?;
        assert_eq!(v4.document_count(), 5);
        for q in [
            "he",
            "hellp",
            "hellp world",
            "hello hell",
            "late",
            "absent",
            "word hello",
        ] {
            for limit in [0, 1, 4] {
                for fuzzy in [false, true] {
                    let want = v1.search(q, limit, fuzzy)?;
                    let got = v4.search(q, limit, fuzzy)?;
                    assert_eq!(
                        serde_json::to_value(got).expect("got"),
                        serde_json::to_value(want).expect("want")
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn hot_prefix_spans_shards_and_metadata_stays_lazy() -> Result<(), Error> {
    let mut files = build(
        (0..22000).map(|i| doc(format!("{i:016}"), "hot")).collect(),
        Analyser::Simple,
    )?;
    let reads = RefCell::new(Vec::new());
    let root: serde_json::Value = serde_json::from_slice(&files["manifest.json"]).expect("root");
    assert_eq!(root["v"], 4);
    assert!(files["manifest.json"].len() < 1024);
    assert_eq!(root["pages"]["terms"]["height"], 1);
    let reader = Reader::open(|p| {
        reads.borrow_mut().push(p.to_owned());
        files
            .get(p)
            .map(Vec::as_slice)
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    })?;
    assert_eq!(reads.borrow().len(), 1);
    assert_eq!(reader.search("hot", 1, false)?[0].id, "0000000000000000");
    assert_eq!(reads.borrow().len(), 7);
    assert_eq!(reader.search("hot", 0, false)?.len(), 22000);
    let file = reader.posting_files("hot")?[0].to_owned();
    drop(reader);
    files.get_mut(&file).expect("terms")[0] ^= 1;
    let damaged = Reader::open(|p| Ok(files[p].as_slice()))?;
    assert!(matches!(
        damaged.search("hot", 1, false),
        Err(Error::Invalid)
    ));
    Ok(())
}

#[test]
fn publication_failures_do_not_expose_a_manifest() {
    let scratch = tempfile::tempdir().expect("scratch");
    let run = |docs, fail| {
        publish_paged(
            docs,
            PublicationOptions::default(),
            Analyser::Simple,
            false,
            &StaticSettings::default(),
            scratch.path(),
            |name, _| {
                assert_ne!(name, "manifest.json");
                if fail && name.starts_with("index/") {
                    return Err(Error::Unavailable);
                }
                Ok(())
            },
        )
    };
    assert_eq!(
        run(vec![Ok(doc("1", "abc")), Ok(doc("1", "other"))], false),
        Err(Error::Invalid)
    );
    assert_eq!(
        run(vec![Ok(doc("1", "abc")), Err(Error::Cancelled)], false),
        Err(Error::Cancelled)
    );
    assert_eq!(
        run(vec![Ok(doc("1", "abc"))], true),
        Err(Error::Unavailable)
    );
    assert_eq!(
        run(vec![Ok(doc("1", &"a".repeat((1 << 20) + 1)))], false),
        Err(Error::Limit)
    );
    assert_eq!(scratch.path().read_dir().expect("list").count(), 0);
}

#[test]
fn paged_collection_reuses_projection_across_engines() -> Result<(), Error> {
    use serde_json::{Value, json};
    let mut files = build(
        vec![doc("a", "hello"), doc("b", "hello hello")],
        Analyser::Simple,
    )?;
    let v4: Value = serde_json::from_slice(&files["manifest.json"]).expect("manifest");
    let pages = &v4["pages"];
    let spec = json!({
        "v":5, "analyzer":"simple", "docCount":2, "documents":pages["documents"],
        "projections":[{"avgdl":v4["avgdl"],"terms":pages["terms"],"grams":pages["grams"]}],
        "engines":{
            "plain":{"type":"bm25","ranking":"bm25","bm25":v4["bm25"],"index":0},
            "boost":{"type":"fields","ranking":"best-field","bm25":v4["bm25"],
                "fields":[{"name":"body","weight":2.0,"index":0}]}
        },
        "plans":{"plain":{"engines":["plain"]},"default":{"engines":["plain","boost"],"fusion":"sum","weights":[1.,1.]}}
    });
    files.insert(
        "manifest.json".into(),
        serde_json::to_vec(&spec).expect("v5"),
    );
    let calls = RefCell::new(Vec::new());
    let reader = Reader::open(|name| {
        calls.borrow_mut().push(name.to_owned());
        Ok(files[name].as_slice())
    })?;
    assert_eq!(reader.document_count(), 2);
    assert_eq!(reader.posting_files("hell")?.len(), 1);
    let hits = reader.query("hell", 2, "default")?;
    assert_eq!(hits.len(), 2);
    assert_eq!(
        calls
            .borrow()
            .iter()
            .filter(|path| pages["terms"]["file"] == path.as_str())
            .count(),
        1
    );
    let plain = reader.query("hell", 2, "plain")?;
    for (a, b) in hits.iter().zip(plain.iter()) {
        assert_eq!(a.id, b.id);
        assert!(b.score.mul_add(-3., a.score).abs() < 1e-12);
    }
    for (key, value) in [
        ("equality", json!({})),
        ("docCount", json!(0)),
        ("projections", json!([])),
        (
            "projections",
            json!([{"avgdl":v4["avgdl"],"terms":pages["terms"]}]),
        ),
        ("projections", json!([{"avgdl":0,"grams":null}])),
        ("documents", json!(null)),
    ] {
        let mut broken = spec.clone();
        broken[key] = value;
        let raw = serde_json::to_vec(&broken).expect("v5");
        assert!(matches!(
            Reader::open(|_| Ok(raw.as_slice())),
            Err(Error::Invalid)
        ));
    }
    Ok(())
}

#[test]
fn reject_fuzzy_reference_absent_from_own_projection() -> Result<(), Error> {
    use serde_json::Value;
    let mut files = build(vec![doc("a", "hello")], Analyser::Simple)?;
    let other = build(vec![doc("b", "schedule")], Analyser::Simple)?;
    let mut spec: Value = serde_json::from_slice(&files["manifest.json"]).expect("manifest");
    let wrong: Value = serde_json::from_slice(&other["manifest.json"]).expect("alternate");
    spec["pages"]["grams"] = wrong["pages"]["grams"].clone();
    files.extend(other);
    files.insert(
        "manifest.json".into(),
        serde_json::to_vec(&spec).expect("broken root"),
    );
    let reader = Reader::open(|name| Ok(files[name].as_slice()))?;
    assert!(matches!(
        reader.search("schedulx", 2, true),
        Err(Error::Invalid)
    ));
    Ok(())
}
