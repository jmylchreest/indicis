//! Compare complete result sets across field-index and scan execution.
use indicis::{
    Changes, CollectionReader, Error, FileStore, Filter, OpenOptions, Record, Request,
    SecondaryFields, Weights, build_secondary, commit_ranges, import_stream_with_leaf_rows,
};
#[test]
fn exact_range_and_conjunction() {
    let dir = tempfile::tempdir().expect("dir");
    let tmp = tempfile::tempdir().expect("scratch");
    let data = (0..5000).map(|n| {
        let mut record = Record::new("n", n.to_string(), "symbol");
        record.tags.insert(
            "name".into(),
            vec!["common".into(), (n % 127).to_string(), "common".into()],
        );
        record
            .metrics
            .insert("line".into(), vec![n - 2500, n - 2499, n - 2500]);
        Ok(record)
    });
    import_stream_with_leaf_rows(dir.path(), Weights::default(), data, tmp.path(), 64, || {
        false
    })
    .expect("import");
    let open = || {
        CollectionReader::open(
            FileStore::open_readonly(dir.path()).expect("store"),
            OpenOptions::default(),
            |_, id| id != "2540",
        )
        .expect("reader")
    };
    let mut oracle = open();
    for (keyword, numeric) in [("name", ""), ("", "line"), ("name", "line")] {
        let spec = SecondaryFields {
            keyword: keyword.into(),
            numeric: numeric.into(),
        };
        let file = tmp.path().join(format!("{keyword}{numeric}"));
        let digest = build_secondary(dir.path(), &file, 1, &spec, || false).expect("build");
        let mut reader = open();
        assert!(matches!(
            reader.attach_secondary(&file, spec.clone(), "bad", || false),
            Err(Error::Invalid)
        ));
        reader
            .attach_secondary(&file, spec.clone(), &digest, || false)
            .expect("attach");
        let eq = Filter::Eq("name".into(), "0".into());
        let range = Filter::Range("line".into(), -500, 500);
        for (filter, eligible) in [
            (eq.clone(), numeric.is_empty()),
            (range.clone(), keyword.is_empty()),
            (Filter::All(vec![eq.clone(), range.clone()]), true),
            (Filter::Any(vec![eq.clone(), range]), false),
            (Filter::Not(Box::new(eq)), false),
            (
                Filter::Eq("name".into(), "absent".into()),
                numeric.is_empty(),
            ),
        ] {
            let mut q = Request::literal("symbol");
            q.filter = filter;
            q.limit = 20;
            let expected = oracle.search(&q).expect("scan");
            let (actual, diagnostics) = reader.search_with_diagnostics(&q).expect("indexed");
            assert_eq!(diagnostics.paged.expect("paged").secondary, eligible);
            assert_eq!(
                serde_json::to_value(actual).expect("actual"),
                serde_json::to_value(expected).expect("oracle")
            );
        }
        if !keyword.is_empty() && !numeric.is_empty() {
            commit_ranges(dir.path(), 1, Changes::default(), || false).expect("commit");
            reader.refresh().expect("refresh");
            assert!(matches!(
                reader.attach_secondary(&file, spec, &digest, || false),
                Err(Error::Invalid)
            ));
        }
    }
}

#[test]
fn separate_residency_limits() {
    let dir = tempfile::tempdir().expect("dir");
    let tmp = tempfile::tempdir().expect("tmp");
    let rows = (0..256).map(|n| Ok(Record::new("n", n.to_string(), "example")));
    import_stream_with_leaf_rows(dir.path(), Weights::default(), rows, tmp.path(), 64, || {
        false
    })
    .expect("import");
    let shared = std::sync::Arc::new(indicis::MemoryBudget::new(1 << 20));
    let mut reader = CollectionReader::open(
        FileStore::open_readonly(dir.path()).expect("store"),
        OpenOptions {
            budget: 1 << 20,
            shared: Some(shared.clone()),
            ..OpenOptions::default()
        },
        |_, _| true,
    )
    .expect("open");
    let q = Request::literal("example");
    for (primary, auxiliary) in [(0, 1 << 20), (1 << 20, 0), (0, 0)] {
        reader.limit_pages(primary, auxiliary).expect("limits");
        assert_eq!(shared.used(), 0);
        for _ in 0..2 {
            let (result, d) = reader.search_with_diagnostics(&q).expect("query");
            let stats = d.paged.expect("paged");
            assert_eq!(result.total, 256);
            assert_eq!(stats.rows_examined, 256);
            assert_eq!(stats.primary_bytes > 0, primary > 0);
            assert_eq!(stats.auxiliary_bytes > 0, auxiliary > 0);
            assert_eq!(shared.used(), stats.primary_bytes + stats.auxiliary_bytes);
        }
    }
}

fn make(id: i64, line: i64) -> Record {
    let mut r = Record::new("n", id.to_string(), "symbol");
    r.fields.insert("name".into(), format!("name{}", line % 3));
    r.numbers.insert("line".into(), line);
    r
}

#[test]
fn coordinated_indexes_match_rebuild_and_preserve_old_head_on_failure() {
    use indicis::{IndexOutput, Key, commit_indexed};
    let root = tempfile::tempdir().expect("index fixture");
    let tmp = tempfile::tempdir().expect("index fixture");
    let path = root.path();
    import_stream_with_leaf_rows(
        path,
        Weights::default(),
        (0..2048).map(|i| Ok(make(i, i))),
        tmp.path(),
        32,
        || false,
    )
    .expect("index fixture");
    let a = SecondaryFields {
        keyword: "name".into(),
        numeric: String::new(),
    };
    let b = SecondaryFields {
        keyword: String::new(),
        numeric: "line".into(),
    };
    let old = tmp.path().join("old");
    let hash = build_secondary(path, &old, 1, &a, || false).expect("index fixture");
    let out = tmp.path().join("name");
    let num = tmp.path().join("line");
    let changes = || Changes {
        records: vec![make(17, -2), make(3000, 42)],
        delete: vec![Key {
            namespace: "n".into(),
            id: "9".into(),
        }],
    };
    let conflict = [IndexOutput {
        destination: &old,
        fields: &a,
        previous: None,
    }];
    assert_eq!(
        commit_indexed(path, 1, changes(), &conflict, || false),
        Err(Error::AlreadyExists)
    );
    let outputs = [
        IndexOutput {
            destination: &out,
            fields: &a,
            previous: Some((&old, &hash)),
        },
        IndexOutput {
            destination: &num,
            fields: &b,
            previous: None,
        },
    ];
    let (n, digests) =
        commit_indexed(path, 1, changes(), &outputs, || false).expect("index fixture");
    assert_eq!(n, 2);
    let mut reader = CollectionReader::open(
        FileStore::open_readonly(path).expect("index fixture"),
        OpenOptions::default(),
        |_, _| true,
    )
    .expect("index fixture");
    let mut q = Request::literal("symbol");
    q.filter = Filter::All(vec![
        Filter::Eq("name".into(), "name0".into()),
        Filter::Range("line".into(), 42, 42),
    ]);
    let expected = reader.search(&q).expect("index fixture");
    assert_eq!(expected.total, 2);
    for i in [1, 0] {
        let rebuilt = tmp.path().join(format!("rebuilt{i}"));
        assert_eq!(
            build_secondary(path, &rebuilt, n, outputs[i].fields, || false).expect("index fixture"),
            digests[i]
        );
        reader
            .attach_secondary(
                outputs[i].destination,
                outputs[i].fields.clone(),
                &digests[i],
                || false,
            )
            .expect("index fixture");
    }
    let (got, diagnostics) = reader.search_with_diagnostics(&q).expect("index fixture");
    assert_eq!(
        serde_json::to_value(got).expect("index fixture"),
        serde_json::to_value(expected).expect("index fixture")
    );
    assert!(diagnostics.paged.expect("index fixture").blocks_visited <= 2);
    q.filter = Filter::Eq("name".into(), "absent".into());
    assert!(
        reader
            .search_with_diagnostics(&q)
            .expect("index fixture")
            .1
            .paged
            .expect("index fixture")
            .secondary
    );
}

#[test]
fn secondary_output_cannot_impersonate_a_commit() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    import_stream_with_leaf_rows(
        path,
        Weights::default(),
        [Ok(make(0, 1))],
        tmp.path(),
        64,
        || false,
    )?;
    let fields = SecondaryFields {
        keyword: "text".into(),
        numeric: String::new(),
    };
    let dest = path.join("commit-2");
    assert_eq!(
        build_secondary(path, &dest, 1, &fields, || false),
        Err(Error::Invalid)
    );
    assert!(!dest.exists());
    assert_eq!(commit_ranges(path, 1, Changes::default(), || false)?, 2);
    Ok(())
}

#[test]
fn ordered_pages_and_locators() {
    use indicis::{CoverFields, CoverQuery, CoverReader, Key};
    let dir = tempfile::tempdir().expect("dir");
    let tmp = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    let weights = projected_schema();
    indicis::configure_block_rows(path, 2).expect("policy");
    let rows = (0..300).map(|n| {
        let mut row = Record::new("n", n.to_string(), "word");
        row.fields.insert("label".into(), "abc".into());
        row.numbers.insert("line".into(), n - 5);
        Ok(row)
    });
    import_stream_with_leaf_rows(path, weights, rows, tmp.path(), 64, || false).expect("import");
    let file = tmp.path().join("cover");
    let spec = CoverFields {
        label: "label".into(),
        number: "line".into(),
        select: ["text".into()].into(),
    };
    let digest = indicis::build_cover(path, 1, &file, &spec, || false).expect("cover");
    let store = FileStore::open_readonly(path).expect("store");
    let cover = CoverReader::open(&store, 1, &file, &spec, &digest, || false).expect("open");
    let mut query = CoverQuery {
        label: "ab",
        prefix: true,
        from: -5,
        through: 0,
        scope: "v1",
    };
    let allow = |_: &str, id: &str| id != "1";
    assert_eq!(
        cover
            .page(&query, None, 0, allow, || false)
            .expect("count")
            .count,
        5
    );
    let first = cover.page(&query, None, 2, allow, || false).expect("first");
    assert_eq!(first.hits[1].id, "2");
    assert!(first.hits[0].fields.contains_key("text"));
    let cursor = first.next.as_ref();
    let last = cover
        .page(&query, cursor, 3, allow, || false)
        .expect("last");
    assert_eq!(last.hits[2].id, "5");
    assert!(last.next.is_none());
    query.scope = "v2";
    assert!(cover.page(&query, cursor, 3, allow, || false).is_err());
    let mut reader = CollectionReader::open(store, OpenOptions::default(), allow).expect("reader");
    let keys = ["299", "1", "missing", "299"].map(|id| Key {
        namespace: "n".into(),
        id: id.into(),
    });
    let lookup = |reader: &mut CollectionReader<FileStore>| {
        reader
            .lookup_many_until(&keys, &["line".into()], || false)
            .expect("lookup")
    };
    let oracle = lookup(&mut reader);
    assert!(
        oracle[0].is_some() && oracle[1].is_none() && oracle[2].is_none() && oracle[3].is_some()
    );
    let loc = SecondaryFields::keys();
    let dest = tmp.path().join("keys");
    let hash = build_secondary(path, &dest, 1, &loc, || false).expect("build");
    reader
        .attach_secondary(&dest, loc, &hash, || false)
        .expect("attach");
    assert_eq!(
        serde_json::to_vec(&lookup(&mut reader)).expect("actual"),
        serde_json::to_vec(&oracle).expect("expected")
    );
    let mut q = Request::literal("word");
    q.filter = Filter::All(vec![
        Filter::Eq("label".into(), "abc".into()),
        Filter::Range("line".into(), -5, 0),
    ]);
    let expected = reader.search(&q).expect("oracle");
    reader
        .attach_cover(&file, &spec, &digest, || false)
        .expect("attach cover");
    let (actual, diag) = reader.search_with_diagnostics(&q).expect("cover join");
    assert!(diag.paged.expect("paged").covering);
    assert_eq!(
        serde_json::to_vec(&expected).expect("expected"),
        serde_json::to_vec(&actual).expect("actual")
    );
    assert_eq!(actual.total, 5);
    q.filter = Filter::Eq("label".into(), "abc".into());
    let (all, diag) = reader.search_with_diagnostics(&q).expect("no range");
    assert!(!diag.paged.expect("paged").secondary);
    assert_eq!(all.total, 299);
    compare_cover_update(path, tmp.path(), &file, &digest, &spec);
}
fn compare_cover_update(
    path: &std::path::Path,
    tmp: &std::path::Path,
    file: &std::path::Path,
    digest: &str,
    spec: &indicis::CoverFields,
) {
    use indicis::Key;
    let previous = Some((1, file, digest));
    commit_ranges(
        path,
        1,
        Changes {
            delete: vec![Key {
                namespace: "n".into(),
                id: "299".into(),
            }],
            ..Changes::default()
        },
        || false,
    )
    .expect("delete");
    let next = tmp.join("updated");
    let fresh = tmp.join("fresh");
    assert!(indicis::update_cover(path, 2, &next, spec, Some((1, file, "bad")), || false).is_err());
    assert!(!next.exists());
    let hash = indicis::update_cover(path, 2, &next, spec, previous, || false).expect("reuse");
    assert_eq!(
        hash,
        indicis::build_cover(path, 2, &fresh, spec, || false).expect("rebuild")
    );
    assert_eq!(
        std::fs::read(next).expect("updated"),
        std::fs::read(fresh).expect("fresh")
    );
}

#[test]
fn shard_lifecycle_and_repack() {
    let dir = tempfile::tempdir().expect("dir");
    let tmp = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    import_stream_with_leaf_rows(
        path,
        Weights::default(),
        (0..1024).map(|n| Ok(labelled(n))),
        tmp.path(),
        64,
        || false,
    )
    .expect("import");
    let mut reader = CollectionReader::open(
        FileStore::open_readonly(path).expect("store"),
        OpenOptions::default(),
        |_, _| true,
    )
    .expect("reader");
    let specs = [
        SecondaryFields::keys(),
        SecondaryFields {
            keyword: "label".into(),
            numeric: String::new(),
        },
    ];
    for spec in &specs {
        assert_eq!(
            indicis::build_shards(path, 1, tmp.path(), spec, || false).expect("build"),
            32
        );
        reader
            .attach_shards(tmp.path(), spec.clone(), || false)
            .expect("attach");
    }
    let mut q = Request::literal("word");
    q.filter = Filter::Eq("label".into(), "abc".into());
    let check = |reader: &mut CollectionReader<FileStore>, indexed, total| {
        let (result, d) = reader.search_with_diagnostics(&q).expect("query");
        assert_eq!(result.total, total);
        assert_eq!(d.paged.expect("paged").secondary, indexed);
        assert!(
            reader
                .lookup_until(
                    &indicis::Key {
                        namespace: "n".into(),
                        id: "5".into()
                    },
                    &[],
                    || false
                )
                .expect("lookup")
                .is_some()
        );
    };
    check(&mut reader, true, 1024);
    assert_eq!(
        indicis::commit_sharded(
            path,
            1,
            Changes {
                records: vec![labelled(1024)],
                delete: vec![]
            },
            tmp.path(),
            &specs,
            || false
        )
        .expect("edit"),
        (2, 2)
    );
    reader.refresh().expect("refresh");
    check(&mut reader, true, 1025);
    let mut budget = indicis::RepackBudget {
        rows: 1025,
        write_bytes: 0,
        workspace: 1 << 20,
        bytes: 0,
        leaf_rows: 4,
    };
    assert!(matches!(
        indicis::repack_range(path, 2, 0, budget, tmp.path(), || false),
        Err(Error::Limit)
    ));
    budget.bytes = 1 << 22;
    assert!(matches!(
        indicis::repack_range(path, 2, 0, budget, tmp.path(), || false),
        Err(Error::Limit)
    ));
    budget.write_bytes = 1 << 22;
    let split = indicis::repack_range(path, 2, 0, budget, tmp.path(), || false).expect("split");
    assert!(split.after > split.before);
    reader.refresh().expect("refresh");
    check(&mut reader, false, 1025);
    budget.leaf_rows = 128;
    let merge = indicis::repack_range(path, 3, 0, budget, tmp.path(), || false).expect("merge");
    assert_eq!(merge.after, 1);
    reader.refresh().expect("refresh");
    check(&mut reader, false, 1025);
}

fn labelled(n: usize) -> Record {
    let mut r = Record::new("n", n.to_string(), "word");
    r.fields.insert("label".into(), "abc".into());
    r
}

#[test]
fn aggregate_workspace() {
    let dir = tempfile::tempdir().expect("dir");
    let tmp = tempfile::tempdir().expect("scratch");
    indicis::import_stream(
        dir.path(),
        Weights::default(),
        [Ok(labelled(1))],
        tmp.path(),
        || false,
    )
    .expect("import");
    let pool =
        std::sync::Arc::new(indicis::MemoryBudget::new(16 << 20).with_workspace_limit(4 << 20));
    let open = |residency| {
        CollectionReader::open(
            FileStore::open_readonly(dir.path()).expect("store"),
            OpenOptions {
                shared: Some(pool.clone()),
                residency,
                budget: 8 << 20,
                ..OpenOptions::default()
            },
            |_, _| true,
        )
        .expect("reader")
    };
    let mut a = open(indicis::Residency::Full);
    let b = std::cell::RefCell::new(open(indicis::Residency::Lazy));
    let q = Request::literal("word");
    let result = a.search_until(&q, || {
        assert_eq!(pool.usage().collections, 4 << 20);
        assert!(matches!(b.borrow_mut().search(&q), Err(Error::Limit)));
        true
    });
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(pool.usage().collections, 0);
    assert_eq!(b.borrow_mut().search(&q).expect("released").total, 1);
}

#[test]
fn heat_hysteresis() {
    let dir = tempfile::tempdir().expect("dir");
    let tmp = tempfile::tempdir().expect("scratch");
    indicis::import_stream(
        dir.path(),
        Weights::default(),
        (0..1024).map(|n| Ok(labelled(n))),
        tmp.path(),
        || false,
    )
    .expect("import");
    let mut tracker = indicis::RangeHeat::default();
    let slot = tracker.record("n", "1", 8);
    let mut step = |generation, stop| {
        tracker.step(
            dir.path(),
            generation,
            indicis::HeatThresholds { hot: 8, cold: 2 },
            indicis::RepackBudget {
                rows: 1024,
                bytes: 1 << 22,
                write_bytes: 1 << 22,
                workspace: 1 << 20,
                leaf_rows: 4,
            },
            tmp.path(),
            || stop,
        )
    };
    assert!(matches!(step(1, true), Err(Error::Cancelled)));
    let (hot, report) = step(1, false).expect("step").expect("split");
    assert_eq!(slot, hot);
    assert!(report.after > 1 && report.written_bytes > 0);
    assert!(step(2, false).expect("wait").is_none());
    let (cold, report) = step(2, false).expect("step").expect("merge");
    assert_eq!(slot, cold);
    assert_eq!(report.after, 1);
}

fn projected_schema() -> Weights {
    use indicis::{FieldPolicy, Kind};
    let field = |kind| FieldPolicy {
        kind,
        analyser: None,
        filter: true,
        sort: false,
        aggregate: false,
        project: true,
        highlight: false,
        similarity: false,
    };
    Weights {
        policy: Some(
            [
                ("text".into(), field(Kind::Text)),
                ("label".into(), field(Kind::Keyword)),
                (
                    "line".into(),
                    FieldPolicy {
                        sort: true,
                        ..field(Kind::Integer)
                    },
                ),
            ]
            .into(),
        ),
        ..Weights::default()
    }
}

#[test]
fn scattered_ranked_projection_survives_replay() {
    let tmp = tempfile::tempdir().expect("scratch");
    let mut oracle = None;
    for cap in [4096, 8, 512] {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path();
        indicis::configure_block_rows(path, cap).expect("configure");
        if cap == 512 {
            indicis::configure_pages(
                path,
                &indicis::PageLayout {
                    bytes: 512,
                    cluster: "label".into(),
                    number: "line".into(),
                },
            )
            .expect("cluster");
        }
        let make = |n: usize| {
            let mut row = labelled(n);
            row.time = i64::try_from(n % 7).expect("time");
            row.numbers
                .insert("line".into(), i64::try_from(n).expect("line"));
            row
        };
        indicis::import_stream(
            path,
            projected_schema(),
            (0..2048).map(|n| Ok(make(n))),
            tmp.path(),
            || false,
        )
        .expect("import");
        let mut reader = CollectionReader::open(
            FileStore::open_readonly(path).expect("store"),
            OpenOptions::default(),
            |_, id| id != "19",
        )
        .expect("reader");
        let spec = SecondaryFields {
            keyword: "label".into(),
            numeric: "line".into(),
        };
        let file = tmp.path().join(cap.to_string());
        let digest = build_secondary(path, &file, 1, &spec, || false).expect("build");
        let mut q = Request::literal("word");
        q.limit = 50;
        q.select = ["text", "line"].map(String::from).into();
        q.filter = Filter::All(vec![
            Filter::Eq("label".into(), "abc".into()),
            Filter::Range("line".into(), 10, 3000),
        ]);
        let results = |r: &mut CollectionReader<FileStore>, indexed| {
            let (out, d) = r.search_with_diagnostics(&q).expect("search");
            assert_eq!(d.paged.expect("paged").secondary, indexed);
            assert!(out.hits.iter().all(|hit| hit.id != "19"));
            serde_json::to_vec(&out).expect("serialize")
        };
        let before = results(&mut reader, false);
        reader
            .attach_secondary(&file, spec, &digest, || false)
            .expect("attach");
        assert_eq!(results(&mut reader, true), before);
        let changes = Changes {
            records: vec![make(2048)],
            delete: vec![indicis::Key {
                namespace: "n".into(),
                id: "100".into(),
            }],
        };
        indicis::append_ranges(
            path,
            1,
            &changes,
            indicis::WalBudget {
                bytes: 8192,
                batches: 2,
            },
            || false,
        )
        .expect("append");
        assert_eq!(results(&mut reader, true), before);
        assert_eq!(indicis::recover_ranges(path, || false), Ok(2));
        reader.refresh().expect("refresh");
        let pair = (before, results(&mut reader, false));
        if let Some(expected) = &oracle {
            assert_eq!(&pair, expected);
        } else {
            oracle = Some(pair);
        }
    }
}

#[test]
fn buffered_cover_crosses_windows_and_skips_unauthorised_rows() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("dir");
    let tmp = tempfile::tempdir().expect("scratch");
    let rows = (0..1100).map(|i| {
        let text = if i == 511 {
            "long".repeat(20000)
        } else {
            format!("field-{i}")
        };
        let mut r = Record::new("events", i.to_string(), text);
        r.fields.insert("label".into(), "group".into());
        r.numbers.insert("line".into(), i);
        Ok(r)
    });
    indicis::import_stream(dir.path(), projected_schema(), rows, tmp.path(), || false)?;
    let spec = indicis::CoverFields {
        label: "label".into(),
        number: "line".into(),
        select: ["text".into()].into(),
    };
    let path = tmp.path().join("by-line");
    let digest = indicis::build_cover(dir.path(), 1, &path, &spec, || false)?;
    let store = FileStore::open_readonly(dir.path())?;
    let view = indicis::CoverReader::open(&store, 1, &path, &spec, &digest, || false)?;
    let query = indicis::CoverQuery {
        label: "group",
        prefix: false,
        from: 0,
        through: 1099,
        scope: "private",
    };
    let allow = |_: &str, id: &str| id != "512";
    let count = view.page(&query, None, 0, allow, || false)?;
    assert_eq!(count.count, 1099);
    assert!(count.hits.is_empty());
    let first = view.page(&query, None, 513, allow, || false)?;
    assert_eq!(first.hits[512].id, "513");
    assert_eq!(
        serde_json::to_value(&first.hits[511].fields["text"]).expect("text"),
        "long".repeat(20000)
    );
    let next = view.page(&query, first.next.as_ref(), 1000, allow, || false)?;
    assert_eq!(next.hits[0].id, "514");
    assert_eq!(next.count + first.count, count.count);
    assert!(next.next.is_none());
    let calls = std::cell::Cell::new(0);
    assert!(matches!(
        view.page(&query, None, 1000, allow, || {
            calls.set(calls.get() + 1);
            calls.get() > 520
        }),
        Err(Error::Cancelled)
    ));
    Ok(())
}

#[test]
fn compact_cover_matches_legacy_across_ties_and_label_runs() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("dir");
    let tmp = tempfile::tempdir().expect("scratch");
    let rows = (0..1100).map(|i| {
        let mut r = Record::new("Ω", format!("{i:05}"), format!("雪 {i}"));
        r.fields.insert(
            "label".into(),
            format!("library/very-long-path-{}", i / 550),
        );
        r.numbers.insert("line".into(), i / 7 - 20);
        Ok(r)
    });
    indicis::import_stream(dir.path(), projected_schema(), rows, tmp.path(), || false)?;
    let spec = indicis::CoverFields {
        label: "label".into(),
        number: "line".into(),
        select: ["text".into(), "label".into(), "line".into()].into(),
    };
    let legacy_file = tmp.path().join("legacy");
    let compact_file = tmp.path().join("compact");
    let legacy_digest = indicis::build_cover(dir.path(), 1, &legacy_file, &spec, || false)?;
    let compact_digest =
        indicis::update_compact_cover(dir.path(), 1, &compact_file, &spec, None, || false)?;
    assert!(
        compact_file.metadata().expect("compact").len()
            < legacy_file.metadata().expect("legacy").len()
    );
    let store = FileStore::open_readonly(dir.path())?;
    let open = |path: &std::path::Path, digest: &str| {
        indicis::CoverReader::open(&store, 1, path, &spec, digest, || false)
    };
    let old = open(&legacy_file, &legacy_digest)?;
    let new = open(&compact_file, &compact_digest)?;
    let query = indicis::CoverQuery {
        label: "library/",
        prefix: true,
        from: -20,
        through: 200,
        scope: "v1",
    };
    let allow = |_: &str, id: &str| id != "00512";
    assert_eq!(new.page(&query, None, 0, allow, || false)?.count, 1099);
    let (mut left, mut right) = (None, None);
    let mut total = 0;
    loop {
        let legacy_page = old.page(&query, left.as_ref(), 31, allow, || false)?;
        let compact_page = new.page(&query, right.as_ref(), 31, allow, || false)?;
        assert_eq!(
            serde_json::to_value(legacy_page.hits).expect("legacy"),
            serde_json::to_value(compact_page.hits).expect("compact")
        );
        total += compact_page.count;
        assert_eq!(legacy_page.next.is_some(), compact_page.next.is_some());
        if legacy_page.next.is_none() {
            break;
        }
        assert!(matches!(
            new.page(&query, legacy_page.next.as_ref(), 31, allow, || false),
            Err(Error::Expired)
        ));
        left = legacy_page.next;
        right = compact_page.next;
    }
    assert_eq!(total, 1099);
    drop(new);
    let mut bytes = std::fs::read(&compact_file).expect("read");
    for i in [0, bytes.len() / 2, bytes.len() - 1] {
        bytes[i] ^= 1;
        std::fs::write(&compact_file, &bytes).expect("mutate");
        assert!(matches!(
            open(&compact_file, &compact_digest),
            Err(Error::Invalid)
        ));
        bytes[i] ^= 1;
    }
    Ok(())
}

#[test]
fn sparse_cache_preserves_positions_permissions_and_projection() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    let rows = (0..8192).map(|n| {
        let mut row = Record::new(
            "events",
            n.to_string(),
            format!("needle {n} {}", "x".repeat(480)),
        );
        row.fields.insert("label".into(), format!("{}", n % 128));
        row.numbers.insert("line".into(), n);
        Ok(row)
    });
    indicis::import_stream(dir.path(), projected_schema(), rows, tmp.path(), || false)?;
    let path = tmp.path().join("by-label");
    let spec = SecondaryFields {
        keyword: "label".into(),
        numeric: String::new(),
    };
    let digest = build_secondary(dir.path(), &path, 1, &spec, || false)?;
    let pool = std::sync::Arc::new(indicis::MemoryBudget::new(17 << 20));
    let open = |mode| {
        CollectionReader::open(
            FileStore::open_readonly(dir.path())?,
            OpenOptions {
                residency: mode,
                budget: 1 << 20,
                workspace: 16 << 20,
                shared: Some(pool.clone()),
                ..OpenOptions::default()
            },
            |_, id| id != "128",
        )
    };
    let mut scan = open(indicis::Residency::Lazy)?;
    let mut reader = open(indicis::Residency::Budgeted)?;
    reader.attach_secondary(&path, spec, &digest, || false)?;
    let mut query = Request::literal("needle");
    query.limit = 40;
    let check = |reader: &mut CollectionReader<FileStore>,
                 query: &Request,
                 scan: &mut CollectionReader<FileStore>| {
        let (result, stats) = reader.search_with_diagnostics(query).expect("indexed");
        assert_eq!(
            serde_json::to_value(result).expect("indexed"),
            serde_json::to_value(scan.search(query).expect("scan")).expect("oracle")
        );
        stats.paged.expect("paged")
    };
    for (label, cold) in [("0", true), ("1", true), ("0", false)] {
        query.filter = Filter::Eq("label".into(), label.into());
        query.select.clear();
        assert_eq!(check(&mut reader, &query, &mut scan).decoded > 0, cold);
        query.select = ["text".into(), "line".into(), "label".into()].into();
        let warm = check(&mut reader, &query, &mut scan);
        assert_eq!(warm.decoded, 0);
        assert!(warm.hits > 0 && pool.used() <= 1 << 20);
        query.offset = 8;
        assert_eq!(check(&mut reader, &query, &mut scan).decoded, 0);
    }
    query.filter = Filter::AnyRecord;
    assert!(check(&mut reader, &query, &mut scan).decoded > 0);
    reader.trim();
    assert_eq!(pool.used(), 0);
    query.filter = Filter::Eq("label".into(), "1".into());
    assert!(check(&mut reader, &query, &mut scan).decoded > 0);
    reader.limit_pages(0, 0)?;
    assert!(check(&mut reader, &query, &mut scan).decoded > 0);
    assert_eq!(pool.used(), 0);
    Ok(())
}

#[test]
fn sparse_subpages_share_a_tight_directory_budget() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    indicis::configure_pages(
        dir.path(),
        &indicis::PageLayout {
            bytes: 16384,
            cluster: "label".into(),
            number: String::new(),
        },
    )?;
    let rows = (0..4096).map(|n| {
        let mut row = Record::new(
            "events",
            n.to_string(),
            format!("needle {n} {}", "x".repeat(240)),
        );
        row.fields.insert("label".into(), format!("{}", n % 128));
        Ok(row)
    });
    indicis::import_stream(dir.path(), Weights::default(), rows, tmp.path(), || false)?;
    let path = tmp.path().join("by-label");
    let spec = SecondaryFields {
        keyword: "label".into(),
        numeric: String::new(),
    };
    let digest = build_secondary(dir.path(), &path, 1, &spec, || false)?;
    let budget = 64 << 10;
    let pool = std::sync::Arc::new(indicis::MemoryBudget::new((16 << 20) + budget));
    let mut reader = CollectionReader::open(
        FileStore::open_readonly(dir.path())?,
        OpenOptions {
            residency: indicis::Residency::Budgeted,
            budget,
            workspace: 16 << 20,
            shared: Some(pool.clone()),
            ..OpenOptions::default()
        },
        |_, id| id != "0",
    )?;
    let mut query = Request::literal("needle");
    query.filter = Filter::Eq("label".into(), "0".into());
    let expected = reader.search(&query)?;
    assert_eq!(expected.total, 31);
    reader.trim();
    reader.attach_secondary(&path, spec.clone(), &digest, || false)?;
    for cold in [true, false] {
        let (result, diagnostics) = reader.search_with_diagnostics(&query)?;
        let d = diagnostics.paged.expect("paged");
        assert_eq!(
            serde_json::to_value(result).expect("result"),
            serde_json::to_value(&expected).expect("scan")
        );
        assert_eq!(d.decoded > 0, cold, "{d:?}");
        assert!(d.primary_bytes + d.auxiliary_bytes <= budget);
        assert_eq!(pool.used(), d.primary_bytes + d.auxiliary_bytes);
    }
    reader.limit_pages(0, budget)?;
    let (_, diagnostics) = reader.search_with_diagnostics(&query)?;
    assert_eq!(diagnostics.paged.expect("paged").primary_bytes, 0);
    reader.trim();
    assert_eq!(pool.used(), 0);

    let mut indexed = CollectionReader::open(
        FileStore::open_readonly(dir.path())?,
        OpenOptions {
            residency: indicis::Residency::Budgeted,
            budget: 1 << 20,
            ..OpenOptions::default()
        },
        |_, id| id != "0",
    )?;
    indexed.attach_secondary(&path, spec, &digest, || false)?;
    // The first and last labels occupy different blocks within a leaf.
    // A full scan must still see every block after both selective reads.
    for (label, warm) in [("0", false), ("99", false), ("0", true), ("99", true)] {
        query.filter = Filter::Eq("label".into(), label.into());
        let (result, diag) = indexed.search_with_diagnostics(&query)?;
        let stats = diag.paged.expect("paged");
        assert_eq!(stats.directory_reads == 0, warm);
        assert_eq!(result.total, if label == "0" { 31 } else { 32 });
        if label == "0" {
            assert_eq!(
                serde_json::to_value(result).expect("indexed"),
                serde_json::to_value(&expected).expect("expected")
            );
        }
    }
    query.filter = Filter::AnyRecord;
    assert_eq!(indexed.search(&query)?.total, 4095);
    Ok(())
}

#[test]
fn ranked_cover_rechecks_permissions_and_preserves_order() -> Result<(), Error> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let dir = tempfile::tempdir().expect("dir");
    let tmp = tempfile::tempdir().expect("scratch");
    let mut schema = projected_schema();
    let policy = schema.policy.as_mut().expect("policy");
    let mut time = policy["line"].clone();
    time.kind = indicis::Kind::Timestamp;
    policy.insert("time".into(), time);
    let rows = (0..600).map(|i| {
        let mut row = Record::new(
            if i % 2 == 0 { "a" } else { "b" },
            i.to_string(),
            if i % 7 == 0 { "other" } else { "word" },
        );
        row.time = i % 5 - 2;
        row.fields.insert("label".into(), format!("value-{i}"));
        Ok(row)
    });
    indicis::import_stream(dir.path(), schema, rows, tmp.path(), || false)?;
    let spec = indicis::CoverFields {
        label: "text".into(),
        number: "time".into(),
        select: ["text".into(), "label".into()].into(),
    };
    let file = tmp.path().join("compact");
    let digest = indicis::update_compact_cover(dir.path(), 1, &file, &spec, None, || false)?;
    let revoked = Arc::new(AtomicBool::new(false));
    let open = || {
        let flag = revoked.clone();
        CollectionReader::open(
            FileStore::open_readonly(dir.path())?,
            OpenOptions::default(),
            move |_, id| !flag.load(Ordering::Relaxed) || id != "104",
        )
    };
    let mut baseline = open()?;
    let mut reader = open()?;
    reader.attach_cover(&file, &spec, &digest, || false)?;
    for deny in [false, true] {
        revoked.store(deny, Ordering::Relaxed);
        for (offset, limit) in [(0, 20), (3, 5), (0, 0), (800, 10)] {
            for order in [indicis::Order::Recent, indicis::Order::Relevance] {
                let mut q = Request::literal("wor");
                q.filter = Filter::Eq("text".into(), "word".into());
                q.select = ["label".into()].into();
                q.order = order;
                q.limit = limit;
                q.offset = offset;
                if offset > 0 {
                    q.namespaces = Some(["a".into()].into());
                }
                let (expected, _) = baseline.search_with_diagnostics(&q)?;
                let (actual, d) = reader.search_with_diagnostics(&q)?;
                assert!(d.paged.expect("paged").covering);
                assert_eq!(
                    serde_json::to_value(actual).expect("actual"),
                    serde_json::to_value(expected).expect("expected")
                );
            }
        }
    }
    let mut q = Request::literal("word");
    q.filter = Filter::Eq("text".into(), "word".into());
    q.select = ["line".into()].into();
    let (_, d) = reader.search_with_diagnostics(&q)?;
    assert!(!d.paged.expect("paged").covering);
    q.select.clear();
    let before = reader.search(&q)?.total;
    indicis::commit_ranges(
        dir.path(),
        1,
        Changes {
            records: vec![Record::new("a", "2", "changed")],
            delete: vec![indicis::Key {
                namespace: "a".into(),
                id: "4".into(),
            }],
        },
        || false,
    )?;
    assert_eq!(reader.search(&q)?.total, before);
    reader.refresh()?;
    let (new, d) = reader.search_with_diagnostics(&q)?;
    assert!(!d.paged.expect("paged").covering);
    assert_eq!(new.total, before - 2);
    Ok(())
}

#[test]
fn locator_cache_rechecks_order_permissions_and_projection() -> Result<(), Error> {
    let src = tempfile::tempdir().expect("src");
    let tmp = tempfile::tempdir().expect("scratch");
    let rows = (0..4096).map(|i| {
        let mut r = Record::new(
            "n",
            i.to_string(),
            format!("record {i} {}", "a".repeat(400)),
        );
        r.numbers.insert("line".into(), i);
        Ok(r)
    });
    indicis::import_stream(src.path(), projected_schema(), rows, tmp.path(), || false)?;
    let path = tmp.path().join("keys");
    let spec = SecondaryFields::keys();
    let digest = build_secondary(src.path(), &path, 1, &spec, || false)?;
    let open = |budget| {
        CollectionReader::open(
            FileStore::open_readonly(src.path())?,
            OpenOptions {
                budget,
                residency: indicis::Residency::Automatic,
                ..Default::default()
            },
            |_, id| id != "5",
        )
    };
    let mut scan = open(0)?;
    let mut r = open(256 << 10)?;
    r.attach_secondary(&path, spec, &digest, || false)?;
    for (i, field) in ["line", "text", "line"].into_iter().enumerate() {
        let keys = [12, 5, 99, 307, 12, 9000].map(|id| indicis::Key {
            namespace: "n".into(),
            id: id.to_string(),
        });
        let fields = [field.to_owned()];
        let want = scan.lookup_many_until(&keys, &fields, || false)?;
        let (got, d) = r.lookup_many_with_diagnostics_until(&keys, &fields, || false)?;
        assert_eq!(serde_json::json!(want), serde_json::json!(got));
        let d = d.expect("paged");
        assert!(d.locator_bytes > 0 && d.rows_examined == 3);
        assert!(d.primary_bytes + d.auxiliary_bytes <= 256 << 10);
        assert_eq!(d.primary_reads == 0, i > 0);
        assert_eq!(d.encoded_bytes == 0, i > 0);
    }
    Ok(())
}
