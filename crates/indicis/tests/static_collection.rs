//! A fields-only publication should contain exactly the objects reachable from its manifest.
use indicis::{
    Analyser, Document, Error, FieldSource, PublicationOptions, Reader, StaticCollection,
    StaticEngine, StaticField, StaticPlan, StaticSettings, publish_collection, publish_static,
};
use serde_json::Value;
use std::{collections::BTreeMap, io};

fn fields() -> StaticCollection {
    StaticCollection {
        equality: vec![],
        engines: BTreeMap::from([(
            "parts".into(),
            StaticEngine::Fields {
                fields: vec![
                    StaticField {
                        name: "title".into(),
                        weight: 3.,
                        source: FieldSource::Title,
                    },
                    StaticField {
                        name: "body".into(),
                        weight: 1.,
                        source: FieldSource::Body,
                    },
                ],
            },
        )]),
        plans: BTreeMap::from([(
            "default".into(),
            StaticPlan {
                engines: vec!["parts".into()],
                fusion: None,
                weights: vec![],
            },
        )]),
    }
}

fn doc() -> Document {
    Document {
        id: "guide".into(),
        url: "/guide".into(),
        title: "Orbits".into(),
        body: format!("{}lateword", "orbits ".repeat(300)),
        meta: BTreeMap::new(),
    }
}

#[test]
fn shared_cards_and_projection_parity() -> Result<(), Box<dyn std::error::Error>> {
    let mut files = BTreeMap::new();
    let mut order = Vec::new();
    let opts = PublicationOptions::default();
    publish_collection(
        &[doc()],
        opts,
        Analyser::Simple,
        true,
        &StaticSettings::default(),
        &fields(),
        |path, data| {
            order.push(path.to_owned());
            assert!(
                files.insert(path.to_owned(), data.to_vec()).is_none(),
                "duplicate {path}"
            );
            Ok(())
        },
    )?;
    assert_eq!(order.pop().as_deref(), Some(opts.manifest));
    let manifest: Value = serde_json::from_slice(&files[opts.manifest])?;
    let parts = manifest["engines"]["parts"]["fields"]
        .as_array()
        .ok_or(Error::Invalid)?;
    assert_eq!(parts.len(), 2);
    let mut expected = BTreeMap::new();
    publish_static(&[doc()], opts, Analyser::Simple, true, |path, data| {
        if path.starts_with("fragment/") || path.starts_with("passage/") {
            expected.insert(path.to_owned(), data.to_vec());
        }
        Ok(())
    })?;
    assert!(expected.keys().any(|p| p.starts_with("passage/")));
    for field in parts {
        let mut d = doc();
        if field["name"] == "title" {
            d.body.clear();
        } else {
            d.title.clear();
        }
        let mut index = Vec::new();
        publish_static(&[d], opts, Analyser::Simple, false, |path, data| {
            if path == opts.manifest {
                index = data.to_vec();
            } else if !path.starts_with("fragment/") {
                expected.insert(path.to_owned(), data.to_vec());
            }
            Ok(())
        })?;
        let mut reference: Value = serde_json::from_slice(&index)?;
        let card = &field["index"]["docs"]["guide"]["frag"];
        assert!(expected.contains_key(card.as_str().ok_or(Error::Invalid)?));
        reference["docs"]["guide"]["frag"] = card.clone();
        assert_eq!(field["index"], reference);
    }
    expected.insert(opts.manifest.into(), files[opts.manifest].clone());
    assert_eq!(files, expected);
    let reader = Reader::open(|path| Ok(io::Cursor::new(&files[path])))?;
    assert_eq!(
        reader.query("lateword", 1, "default")?[0].card.title,
        "Orbits"
    );
    Ok(())
}

#[test]
fn invalid_collection_does_not_write() {
    let mut bad = fields();
    bad.plans.clear();
    for (docs, config) in [(vec![doc()], bad), (vec![doc(), doc()], fields())] {
        let result = publish_collection(
            &docs,
            PublicationOptions::default(),
            Analyser::Simple,
            false,
            &StaticSettings::default(),
            &config,
            |_, _| panic!("invalid input wrote files"),
        );
        assert!(matches!(result, Err(Error::Invalid)));
    }
}

#[test]
fn compact_single_engine_uses_stable_names_and_shared_columns()
-> Result<(), Box<dyn std::error::Error>> {
    for inline_bytes in [0, 1] {
        let mut files = BTreeMap::new();
        let opts = PublicationOptions::default();
        indicis::CompactOptions {
            inline_bytes,
            ..Default::default()
        }
        .publish(
            &[doc()],
            opts,
            Analyser::Simple,
            &StaticSettings::default(),
            &fields(),
            |path, data| {
                assert!(files.insert(path.to_owned(), data.to_vec()).is_none());
                Ok(())
            },
        )?;
        let m: Value = serde_json::from_slice(&files[opts.manifest])?;
        assert_eq!(m["v"], 3);
        assert_eq!(m["analyzer"], "simple");
        assert_eq!(m["engines"]["parts"]["type"], "fields");
        assert_eq!(m["engines"]["parts"]["ranking"], "best-field");
        assert_eq!(m["fragments"].is_string(), inline_bytes == 1);
        assert_eq!(m["projections"].as_array().ok_or(Error::Invalid)?.len(), 2);
        let reader = Reader::open(|path| Ok(io::Cursor::new(&files[path])))?;
        assert_eq!(
            reader.query("lateword", 1, "default")?[0].card.title,
            "Orbits"
        );
    }
    Ok(())
}

#[test]
fn budgeted_reads_are_snapshot_local_and_trim_safe() -> Result<(), Box<dyn std::error::Error>> {
    let mut files = BTreeMap::new();
    indicis::CompactOptions {
        inline_bytes: 1,
        ..Default::default()
    }
    .publish(
        &[doc()],
        PublicationOptions::default(),
        Analyser::Simple,
        &StaticSettings::default(),
        &fields(),
        |path, data| {
            files.insert(path.to_owned(), data.to_vec());
            Ok(())
        },
    )?;
    let reads = std::cell::Cell::new(0);
    let get = |path: &str| {
        reads.set(reads.get() + 1);
        Ok(io::Cursor::new(&files[path]))
    };
    let snapshot = indicis::StaticSnapshot::open(get, "manifest.json", 1 << 20)?;
    assert_eq!(reads.get(), 1);
    let reader = snapshot.reader(get);
    let cold = reader.query("orbits", 1, "default")?;
    let count = reads.get();
    assert!(count > 1);
    let warm = snapshot.reader(get).query("orbits", 1, "default")?;
    assert_eq!(serde_json::to_value(&cold)?, serde_json::to_value(warm)?);
    assert_eq!(reads.get(), count);
    assert!(snapshot.stats().hits > 0);
    let other = indicis::StaticSnapshot::open(get, "manifest.json", 1)?;
    let limited = other.reader(get).query("orbits", 1, "default")?;
    assert_eq!(serde_json::to_value(cold)?, serde_json::to_value(limited)?);
    assert!(other.stats().bypasses > 0);
    assert_eq!(other.stats().used, 0);
    snapshot.trim();
    assert_eq!(snapshot.stats().entries, 0);
    // A host callback may re-enter the reader and trim while a posting is pinned.
    let reentrant = snapshot.reader(|path: &str| {
        snapshot.trim();
        get(path)
    });
    assert_eq!(reentrant.query("orbits", 1, "default")?[0].id, "guide");
    snapshot.trim();
    assert_eq!(snapshot.stats().used, 0);
    Ok(())
}

#[test]
fn identifier_equality_before_limit() -> Result<(), Box<dyn std::error::Error>> {
    let mut spec = fields();
    spec.equality = vec!["kind".into()];
    let docs = ["a", "b"].map(|id| Document {
        id: id.into(),
        title: "HTTPServer2File".into(),
        body: String::new(),
        meta: BTreeMap::from([("kind".into(), id.into())]),
        ..doc()
    });
    let mut files = BTreeMap::new();
    indicis::CompactOptions::default().publish(
        &docs,
        PublicationOptions::default(),
        Analyser::Identifier,
        &StaticSettings::default(),
        &spec,
        |path, data| {
            files.insert(path.to_owned(), data.to_vec());
            Ok(())
        },
    )?;
    let mut manifest: Value = serde_json::from_slice(&files["manifest.json"])?;
    assert_eq!(manifest["analyzer"], "identifier");
    let predicate = BTreeMap::from([("kind".into(), "b".into())]);
    let get = |path: &str| Ok(io::Cursor::new(&files[path]));
    let reader = Reader::open(get)?;
    let hits = reader.query_equal("server", 1, "default", &predicate)?;
    assert_eq!(hits[0].id, "b");
    assert!(
        reader
            .query_equal("server", 1, "default", &BTreeMap::new())
            .is_err()
    );
    let eager = reader.into_eager()?;
    assert_eq!(
        eager.query_equal("server", 1, "default", &predicate)?[0].id,
        "b"
    );
    manifest["equality"]["kind"]["missing"] = "b".into();
    files.insert("manifest.json".into(), serde_json::to_vec(&manifest)?);
    assert!(Reader::open(|path| Ok(io::Cursor::new(&files[path]))).is_err());
    Ok(())
}

#[test]
fn auto_cache_prefill_and_pins() -> Result<(), Box<dyn std::error::Error>> {
    use indicis::{StaticResidency, StaticSnapshot};
    let mut files = BTreeMap::new();
    indicis::CompactOptions {
        inline_bytes: 1,
        ..Default::default()
    }
    .publish(
        &[doc()],
        PublicationOptions::default(),
        Analyser::Simple,
        &StaticSettings::default(),
        &fields(),
        |path, bytes| {
            files.insert(path.to_owned(), bytes.to_vec());
            Ok(())
        },
    )?;
    let get = |path: &str| Ok(io::Cursor::new(&files[path]));
    let full = StaticSnapshot::open_auto(get, "manifest.json", 1 << 20)?;
    let initial = full.stats();
    assert_eq!(initial.mode, StaticResidency::Full);
    let no_io = full.reader(|_| -> io::Result<io::Empty> { panic!("full reader missed") });
    assert_eq!(no_io.query("orbits", 1, "default")?[0].id, "guide");
    assert_eq!(initial.decoded, full.stats().decoded);
    let partial = StaticSnapshot::open_auto(get, "manifest.json", initial.used - 1)?;
    let stats = partial.stats();
    assert_eq!(stats.mode, StaticResidency::Budgeted);
    assert_eq!(stats.evictions, 0);
    assert_eq!(stats.bypasses, 1);
    assert!(stats.used > 0 && stats.used <= stats.limit);
    full.trim();
    assert_eq!(full.stats().mode, StaticResidency::Budgeted);
    let pinned = std::cell::Cell::new(0);
    let reader = full.reader(|path| {
        let stats = full.stats();
        assert!(stats.pinned <= stats.used);
        pinned.set(pinned.get().max(stats.pinned));
        get(path)
    });
    assert_eq!(reader.query("orbits", 1, "default")?[0].id, "guide");
    assert!(pinned.get() > 0);
    assert_eq!(full.stats().pinned, 0);
    Ok(())
}

#[test]
fn bounded_merge_matches_exhaustive_scores() -> Result<(), Box<dyn std::error::Error>> {
    let mut spec = fields();
    spec.engines.insert("parts".into(), StaticEngine::Bm25);
    spec.equality = vec!["kind".into()];
    let docs: Vec<_> = (0..4097)
        .map(|i| Document {
            id: format!("doc-{i}"),
            url: format!("/{i}"),
            title: "common".into(),
            body: format!("commonplace {}", "common ".repeat(i % 5)),
            meta: BTreeMap::from([("kind".into(), (i % 3).to_string())]),
        })
        .collect();
    let mut files = BTreeMap::new();
    indicis::CompactOptions::default().publish(
        &docs,
        PublicationOptions::default(),
        Analyser::Simple,
        &StaticSettings::default(),
        &spec,
        |path, data| {
            files.insert(path.to_owned(), data.to_vec());
            Ok(())
        },
    )?;
    let reader = Reader::open(|path| Ok(io::Cursor::new(&files[path])))?;
    let predicate = BTreeMap::from([("kind".into(), "2".into())]);
    let all = reader.query_equal("comm", 0, "default", &predicate)?;
    assert!(all.len() > 1000);
    for k in [1, 7, 200, 1500] {
        let got = reader.query_equal("comm", k, "default", &predicate)?;
        assert_eq!(got.len(), k.min(all.len()));
        for (a, b) in got.iter().zip(&all) {
            assert_eq!(a.id, b.id);
            assert_eq!(a.score.to_bits(), b.score.to_bits());
        }
    }
    Ok(())
}

#[test]
fn pooled_query_reservations_end_on_error_and_unwind() -> Result<(), Box<dyn std::error::Error>> {
    use indicis::{
        MemoryBudget, ResourceLimits, ResourceUsage, StaticCacheOptions, StaticQueryLimits,
        StaticSnapshot,
    };
    use std::sync::Arc;
    let mut files = BTreeMap::new();
    indicis::CompactOptions::default().publish(
        &[doc()],
        PublicationOptions::default(),
        Analyser::Simple,
        &StaticSettings::default(),
        &fields(),
        |path, data| {
            files.insert(path.to_owned(), data.to_vec());
            Ok(())
        },
    )?;
    let get = |path: &str| Ok(io::Cursor::new(&files[path]));
    for (decoded, results) in [
        (1, 65536),
        (65536, 1),
        (65536, 65536),
        (usize::MAX, usize::MAX),
    ] {
        let pool = Arc::new(MemoryBudget::with_limits(ResourceLimits {
            retained: 1024,
            static_cache: 0,
            derived: 1024,
            queries: Some(StaticQueryLimits {
                workspace: 128 << 10,
                decoded,
                results,
            }),
        }));
        let snapshot = StaticSnapshot::open_with(
            get,
            "manifest.json",
            StaticCacheOptions {
                limit: 1024,
                automatic: false,
                shared: Some(pool.clone()),
            },
        )?;
        if decoded == 65536 && results == 65536 {
            let panics =
                snapshot.reader(|_: &str| -> io::Result<io::Empty> { panic!("host error") });
            let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                panics.query("orbits", 1, "default")
            }));
            assert!(failure.is_err());
            assert_eq!(pool.usage(), ResourceUsage::default());
            let reader = snapshot.reader(|path: &str| {
                assert_eq!(pool.usage().decoded, decoded);
                assert_eq!(pool.usage().results, results);
                assert!(matches!(
                    snapshot.reader(get).query("orbits", 1, "default"),
                    Err(Error::Limit)
                ));
                get(path)
            });
            assert_eq!(reader.query("orbits", 1, "default")?[0].id, "guide");
        } else {
            assert!(matches!(
                snapshot.reader(get).query("orbits", 1, "default"),
                Err(Error::Limit)
            ));
        }
        assert_eq!(pool.usage(), ResourceUsage::default());
    }
    Ok(())
}

fn split_field_documents() -> Vec<Document> {
    [
        ("a", "red", "moon"),
        ("b", "red", "red reed"),
        ("c", "moon", "red"),
        ("d", "", ""),
    ]
    .into_iter()
    .map(|(id, title, body)| Document {
        id: id.into(),
        title: title.into(),
        body: body.into(),
        url: format!("/{id}"),
        meta: BTreeMap::from([("class".into(), id.into())]),
    })
    .collect()
}

#[test]
fn compact_bm25f_scores_evidence_before_saturation() -> Result<(), Box<dyn std::error::Error>> {
    let docs = split_field_documents();
    let mut spec = fields();
    spec.equality = vec!["class".into()];
    let Some(StaticEngine::Fields { fields }) = spec.engines.get_mut("parts") else {
        return Err(Error::Invalid.into());
    };
    fields[0].weight = 1.;
    let mut files = BTreeMap::new();
    let opts = indicis::CompactOptions {
        inline_bytes: 1,
        scoring: BTreeMap::from([("parts".into(), indicis::Scoring { k1: 1., b: 0. })]),
        passages: false,
    };
    let publication = PublicationOptions {
        fuzzy: true,
        ..Default::default()
    };
    opts.publish(
        &docs,
        publication,
        Analyser::Simple,
        &StaticSettings::default(),
        &spec,
        |name, data| {
            files.insert(name.to_owned(), data.to_vec());
            Ok(())
        },
    )?;
    let reader = Reader::open(|path| Ok(io::Cursor::new(&files[path])))?;
    let legacy = reader.query("red moon", 10, "default")?;
    assert_eq!(legacy[0].score, (5_f64 / 1.5).ln());
    let mut manifest: Value = serde_json::from_slice(&files[publication.manifest])?;
    manifest["engines"]["parts"]["ranking"] = "bm25f".into();
    let mut published = BTreeMap::new();
    let publish = |name: &str, published: &mut BTreeMap<String, Vec<u8>>| {
        opts.publish_with_bm25f(
            &docs,
            publication,
            Analyser::Simple,
            &StaticSettings::default(),
            &spec,
            &[name.to_owned()].into(),
            |path, data| {
                published.insert(path.to_owned(), data.to_vec());
                Ok(())
            },
        )
    };
    assert!(matches!(
        publish("missing", &mut published),
        Err(Error::Invalid)
    ));
    assert!(published.is_empty());
    publish("parts", &mut published)?;
    assert_eq!(
        serde_json::from_slice::<Value>(&published[publication.manifest])?,
        manifest
    );
    files.insert(
        publication.manifest.to_owned(),
        published[publication.manifest].clone(),
    );
    assert_eq!(published, files);
    let reader = Reader::open(|path| Ok(io::Cursor::new(&files[path])))?;
    let red = (5_f64 / 3.5).ln();
    let moon = (5_f64 / 2.5).ln();
    for text in ["red moon", "red red moon", "red moo", "red monn"] {
        let hits = reader.query(text, 10, "default")?;
        assert_eq!(
            hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
            ["a", "c", "b"],
            "{text}"
        );
        assert_eq!(hits[0].score, red + moon);
        assert_eq!(hits[1].score, hits[0].score);
        assert_eq!(hits[2].score, red * 2. * 2. / 3.);
    }
    // "re" sees red and reed as one group. A repeated token counts once,
    // while a distinct overlapping prefix supplies another contribution.
    let prefix = red * 3. * 2. / 4.;
    assert_eq!(reader.query("re re", 1, "default")?[0].score, prefix);
    assert_eq!(
        reader.query("re red", 1, "default")?[0].score,
        prefix + red * 4. / 3.
    );
    let filtered = reader.query_equal(
        "red moon",
        1,
        "default",
        &BTreeMap::from([("class".into(), "c".into())]),
    )?;
    assert_eq!(filtered[0].score, red + moon);
    let eager = reader.into_eager()?;
    assert_eq!(eager.query("red monn", 10, "default")?[0].score, red + moon);
    Ok(())
}
