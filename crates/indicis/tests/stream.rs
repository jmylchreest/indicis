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

fn import_point_pages(root: &std::path::Path) -> Result<(), Error> {
    let tmp = tempfile::tempdir().expect("scratch");
    indicis::configure_block_rows(root, 8)?;
    let rows = (0..1024).map(|i| {
        Ok(Record::new(
            if i % 2 == 0 { "a" } else { "b" },
            i.to_string(),
            "demo",
        ))
    });
    indicis::import_stream_with_leaf_rows(
        root,
        Weights::default(),
        rows,
        tmp.path(),
        4096,
        || false,
    )?;
    Ok(())
}

#[test]
fn warm_point_pages_preserve_exact_keys_and_release_their_charge() -> Result<(), Error> {
    use indicis::{CollectionReader, OpenOptions, Residency};
    let dir = tempfile::tempdir().expect("dir");
    import_point_pages(dir.path())?;
    let pool = std::sync::Arc::new(indicis::MemoryBudget::new(8 << 20));
    let mut r = CollectionReader::open(
        FileStore::open_readonly(dir.path())?,
        OpenOptions {
            residency: Residency::Budgeted,
            budget: 4 << 20,
            workspace: 1 << 20,
            shared: Some(pool.clone()),
            ..OpenOptions::default()
        },
        |_, id| id != "13",
    )?;
    let key = |namespace: &str, i: usize| Key {
        namespace: namespace.into(),
        id: i.to_string(),
    };
    let keys: Vec<_> = (0..1024)
        .map(|i| key(if i % 2 == 0 { "a" } else { "b" }, i))
        .collect();
    let batch_hits = |r: &mut CollectionReader<FileStore>| -> Result<Vec<bool>, Error> {
        Ok(r.lookup_many_until(&keys, &[], || false)?
            .iter()
            .map(Option::is_some)
            .collect())
    };
    let expected = batch_hits(&mut r)?;
    let batch = r.page_stats().expect("paged");
    let shared = pool.usage().primary;
    assert_eq!(batch.used as u64, batch.decoded);
    for (i, k) in keys.iter().enumerate() {
        assert_eq!(r.lookup_until(k, &[], || false)?.is_some(), expected[i]);
        assert_eq!(expected[i], i != 13);
    }
    let cold = r.page_stats().expect("paged");
    assert_eq!(cold.misses, batch.misses);
    assert!(
        cold.used > batch.used,
        "batch-warmed pages should gain hints"
    );
    assert_eq!(pool.usage().primary - shared, cold.used - batch.used);
    assert_eq!(batch_hits(&mut r)?, expected);
    for i in 0..1024 {
        let a = key("a", i);
        let b = key("b", i);
        assert_eq!(r.lookup_until(&a, &[], || false)?.is_some(), i % 2 == 0);
        assert_eq!(
            r.lookup_until(&b, &[], || false)?.is_some(),
            i % 2 == 1 && i != 13
        );
    }
    let warm = r.page_stats().expect("paged");
    assert_eq!(cold.misses, warm.misses);
    assert_eq!(cold.used, warm.used);
    assert!(warm.hits > cold.hits);
    r.trim();
    assert_eq!(r.page_stats().expect("paged").used, 0);
    assert_eq!(pool.usage().primary, 0);
    // A full cache must keep the records even if hints no longer fit.
    r.limit_pages(batch.used, 0)?;
    assert_eq!(batch_hits(&mut r)?, expected);
    let full = r.page_stats().expect("paged");
    assert_eq!(full.used, batch.used);
    assert!(r.lookup_until(&key("a", 2), &[], || false)?.is_some());
    let limited = r.page_stats().expect("paged");
    assert_eq!(limited.used, full.used);
    assert_eq!(limited.evictions, full.evictions);
    r.limit_pages(batch.used / 4, 0)?;
    let before = r.page_stats().expect("paged");
    for (i, k) in keys.iter().take(128).enumerate() {
        assert_eq!(r.lookup_until(k, &[], || false)?.is_some(), expected[i]);
    }
    let after = r.page_stats().expect("paged");
    assert!(after.evictions > before.evictions);
    assert!(after.used <= batch.used / 4);
    assert_eq!(after.used, pool.usage().primary);
    assert!(matches!(
        r.lookup_many_until(&keys, &[], || true),
        Err(Error::Cancelled)
    ));
    r.limit_pages(0, 0)?;
    assert_eq!(pool.usage().primary, 0);
    assert!(r.lookup_until(&key("a", 2), &[], || false)?.is_some());
    assert_eq!(r.page_stats().expect("paged").used, 0);
    Ok(())
}
