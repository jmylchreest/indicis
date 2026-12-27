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
