//! Streamed and in-memory imports must agree across spill and routing boundaries.
use indicis::{
    Batch, Changes, Error, FieldPolicy, FileStore, Filter, Key, Kind, PageOptions, PagedReader,
    Record, Request, Resident, Weights, commit_ranges, import_stream,
};

#[test]
fn last_record_wins_across_runs_and_reopen() {
    let tmp = tempfile::tempdir().expect("scratch");
    let dir = tempfile::tempdir().expect("store");
    let input = || {
        (0..12000).map(|i| {
            let mut r = Record::new("n", format!("{}", i % 11000), format!("needle {}", i % 13));
            r.numbers.insert("seq".into(), i);
            r.fields.insert("padding".into(), "x".repeat(600));
            Ok(r)
        })
    };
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
    let weights = || Weights {
        policy: Some(
            [
                ("text".into(), field(Kind::Text)),
                ("padding".into(), field(Kind::Keyword)),
                ("seq".into(), field(Kind::Integer)),
            ]
            .into(),
        ),
        ..Weights::default()
    };
    let mut q = Request::literal("needle");
    q.filter = Filter::Range("seq".into(), 11000, 11999);
    q.select = ["text", "seq"].map(String::from).into();
    let reference = Resident::from_batch(Batch {
        version: 1,
        weights: weights(),
        records: input().collect::<Result<Vec<_>, Error>>().expect("rows"),
        queries: vec![],
    })
    .expect("batch");
    let mut expected = reference.search(&q).expect("search");
    assert_eq!(expected.total, 1000);
    let resident = Resident::from_stream(weights(), input(), tmp.path(), || false).expect("stream");
    assert_eq!(
        serde_json::to_value(resident.search(&q).expect("search")).expect("json"),
        serde_json::to_value(&expected).expect("json")
    );
    import_stream(dir.path(), weights(), input(), tmp.path(), || false).expect("publish");
    assert_eq!(tmp.path().read_dir().expect("scratch").count(), 0);
    let mut reader = PagedReader::open(
        FileStore::open_readonly(dir.path()).expect("store"),
        PageOptions {
            cache: 0,
            workspace: 8 << 20,
            shared: None,
        },
    )
    .expect("reader");
    let run = |reader: &mut PagedReader<_>| {
        reader
            .search_until(&q, |_, _| true, || false)
            .expect("query")
    };
    expected.generation = 1;
    assert_eq!(
        serde_json::to_value(run(&mut reader)).expect("json"),
        serde_json::to_value(expected).expect("json")
    );
    let edit = || Changes {
        records: vec![Record::new("n", "0", "changed")],
        delete: vec![Key {
            namespace: "n".into(),
            id: "1".into(),
        }],
    };
    assert_eq!(commit_ranges(dir.path(), 1, edit(), || false), Ok(2));
    assert_eq!(
        commit_ranges(dir.path(), 1, edit(), || false),
        Err(Error::Expired)
    );
    assert_eq!(run(&mut reader).total, 1000);
    reader.refresh().expect("refresh");
    assert_eq!(run(&mut reader).total, 998);
}

#[test]
fn aborted_stream_never_publishes() {
    let tmp = tempfile::tempdir().expect("scratch");
    let dir = tempfile::tempdir().expect("store");
    let row = || Record::new("n", "1", "hot");
    for input in [
        vec![Ok(row()), Err(Error::Unavailable)],
        vec![Ok(Record::new("", "1", "invalid")), Ok(row())],
        vec![Ok(Record::new("n", "1", "x".repeat((1 << 20) + 1)))],
    ] {
        assert!(
            import_stream(dir.path(), Weights::default(), input, tmp.path(), || false).is_err()
        );
    }
    let has = |prefix: &str| {
        dir.path()
            .read_dir()
            .expect("dir")
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(prefix))
    };
    assert_eq!(
        import_stream(
            dir.path(),
            Weights::default(),
            [Ok(row())],
            tmp.path(),
            || has("range-")
        ),
        Err(Error::Cancelled)
    );
    assert!(!has("commit-"));
    assert_eq!(
        import_stream(
            dir.path(),
            Weights::default(),
            [Ok(row())],
            tmp.path(),
            || false
        ),
        Ok(1)
    );
    assert!(
        import_stream(
            dir.path(),
            Weights::default(),
            [Ok(row())],
            tmp.path(),
            || false
        )
        .is_err()
    );
}

#[test]
#[ignore = "release capacity probe with four million live keys"]
fn resident_capacity() {
    let scratch = tempfile::tempdir().expect("scratch");
    for count in [3_999_999, 4_000_000, 4_000_001] {
        let view = Resident::from_stream(
            Weights::default(),
            (0..count).map(|i| Ok(Record::new("n", i.to_string(), "hot"))),
            scratch.path(),
            || false,
        )
        .expect("staged");
        let mut q = Request::literal("hot");
        q.limit = 1;
        let result = view.search(&q).expect("all keys");
        assert_eq!(result.total, count);
        assert_eq!(result.unique, 1);
        assert_eq!(result.hits[0].frequency, count);
    }
}

#[test]
fn lookup_checks_scope_and_selected_path() {
    use indicis::{CollectionReader, OpenOptions, Residency};
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    let rows = (0..300).map(|i| Ok(Record::new("n", format!("{i}"), "demo")));
    import_stream(dir.path(), Weights::default(), rows, tmp.path(), || false).expect("import");
    let mut reader = CollectionReader::open(
        FileStore::open_readonly(dir.path()).expect("store"),
        OpenOptions {
            residency: Residency::Lazy,
            ..OpenOptions::default()
        },
        |_, id| id != "7",
    )
    .expect("open");
    let key = |id: &str| Key {
        namespace: "n".into(),
        id: id.into(),
    };
    let mut read = |id: &str| reader.lookup_until(&key(id), &[], || false);
    assert!(read("7").expect("hidden").is_none());
    assert!(read("9").expect("present").is_some());
    assert!(read("missing").expect("missing").is_none());
    assert!(matches!(
        reader.lookup_until(&key("9"), &[], || true),
        Err(Error::Cancelled)
    ));
    for entry in dir.path().read_dir().expect("list") {
        let path = entry.expect("entry").path();
        if path
            .file_name()
            .expect("name")
            .to_string_lossy()
            .starts_with("range-")
        {
            std::fs::write(path, b"invalid").expect("corrupt");
        }
    }
    assert!(matches!(
        reader.lookup_until(&key("9"), &[], || false),
        Err(Error::Invalid)
    ));
}

#[test]
fn grouped_lookup_parity() {
    use indicis::{CollectionReader, OpenOptions, Residency};
    let dir = tempfile::tempdir().expect("dir");
    let tmp = tempfile::tempdir().expect("scratch");
    let rows = (0..200).map(|i| Ok(Record::new("n", i.to_string(), "demo")));
    indicis::import_stream_with_leaf_rows(
        dir.path(),
        Weights::default(),
        rows,
        tmp.path(),
        3,
        || false,
    )
    .expect("import");
    let keys = ["1", "2", "1", "missing", "17"].map(|id| Key {
        namespace: "n".into(),
        id: id.into(),
    });
    for residency in [
        Residency::Lazy,
        Residency::Budgeted,
        Residency::Full,
        Residency::Automatic,
    ] {
        let open = |workspace| {
            CollectionReader::open(
                FileStore::open_readonly(dir.path()).expect("store"),
                OpenOptions {
                    residency,
                    budget: 1 << 20,
                    workspace,
                    ..OpenOptions::default()
                },
                |_, id| id != "2",
            )
            .expect("reader")
        };
        let mut reader = open(1 << 20);
        let result = reader
            .lookup_many_until(&keys, &[], || false)
            .expect("batch");
        assert_eq!(
            result.iter().map(Option::is_some).collect::<Vec<_>>(),
            [true, false, true, false, true]
        );
        assert!(matches!(
            reader.lookup_many_until(&keys, &[], || true),
            Err(Error::Cancelled)
        ));
        assert!(matches!(
            open(32).lookup_many_until(&keys, &[], || false),
            Err(Error::Limit)
        ));
    }
}
