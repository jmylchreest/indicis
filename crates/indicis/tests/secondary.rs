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
