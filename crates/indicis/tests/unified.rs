//! Exact parity and policy resolution tests for the unified `CollectionReader` API.
use indicis::{
    Changes, CollectionReader, Database, Engine, FileStore, MemoryBudget, OpenOptions, Options,
    Record, Request, Residency, Weights,
};
use std::sync::Arc;

#[test]
fn unified_collection_preserves_exact_parity_across_residency_modes() {
    let dir = tempfile::tempdir().expect("dir");
    let store = FileStore::open(dir.path()).expect("store");
    let rows: Vec<Record> = (0..60)
        .map(|i| {
            let word = if i % 6 == 0 { "needle" } else { "haystack" };
            Record::new(
                if i % 2 == 0 { "ns-a" } else { "ns-b" },
                format!("{i:03}"),
                format!("{word} item{i}"),
            )
        })
        .collect();
    let writer =
        Database::import(store, Weights::default(), Options::default(), rows).expect("import");
    assert_eq!(writer.generation(), 1);
    drop(writer);

    let q = Request::literal("needle");
    let pool = Arc::new(MemoryBudget::new(8 << 20));

    let modes = [
        (Residency::Lazy, 0, Residency::Lazy),
        (Residency::Budgeted, 1 << 20, Residency::Budgeted),
        (Residency::Full, 4 << 20, Residency::Full),
        (Residency::Automatic, 0, Residency::Lazy),
        (Residency::Automatic, 1, Residency::Budgeted),
        (Residency::Automatic, 4 << 20, Residency::Budgeted),
    ];
    for (requested, budget, expected) in modes {
        let store = FileStore::open(dir.path()).expect("reopen");
        let mut reader = CollectionReader::open(
            store,
            OpenOptions {
                residency: requested,
                engines: vec![Engine::Trigram, Engine::Equality],
                prepare: requested == Residency::Full,
                budget,
                workspace: 1 << 20,
                shared: Some(pool.clone()),
            },
            |ns, _| ns == "ns-a",
        )
        .expect("open collection");
        assert_eq!(reader.residency(), expected);
        assert_eq!(reader.generation(), 1);
        let res = reader.search(&q).expect("search");
        assert_eq!(res.total, 10);
        reader.trim();
        assert_eq!(reader.refresh().expect("refresh"), 1);
        drop(reader);
    }
    assert_eq!(pool.usage(), indicis::ResourceUsage::default());
}

#[test]
fn unified_automatic_keeps_directory_v2_paged() {
    let dir = tempfile::tempdir().expect("dir");
    let store = FileStore::open(dir.path()).expect("store");
    let rows = vec![
        Record::new("ns-a", "1", "needle alpha"),
        Record::new("ns-b", "2", "needle beta"),
    ];
    let mut writer =
        Database::import(store, Weights::default(), Options::default(), rows).expect("import");
    assert_eq!(
        writer
            .commit(
                1,
                Changes {
                    records: vec![Record::new("ns-a", "3", "needle gamma")],
                    delete: Vec::new(),
                },
            )
            .expect("commit"),
        2
    );
    assert_eq!(writer.publish_directory(2).expect("publish v2"), 3);
    drop(writer);

    let store = FileStore::open(dir.path()).expect("reopen");
    let mut reader = CollectionReader::open(
        store,
        OpenOptions {
            residency: Residency::Automatic,
            budget: 8 << 20,
            ..OpenOptions::default()
        },
        |ns, _| ns == "ns-a",
    )
    .expect("open v2");
    assert_eq!(reader.residency(), Residency::Budgeted);
    assert_eq!(reader.generation(), 3);
    assert_eq!(
        reader.search(&Request::literal("needle")).expect("q").total,
        2
    );
}

#[test]
fn decoded_allowance_covers_snapshot_and_reused_live_chunks() {
    let dir = tempfile::tempdir().expect("directory");
    let mut db = Database::import(
        FileStore::open(dir.path()).expect("writer"),
        Weights::default(),
        Options::default(),
        vec![Record::new("a", "1", "one")],
    )
    .expect("import");
    let open = |snapshot, residency, bytes| {
        CollectionReader::open_with_decoded_limit(
            FileStore::open_readonly(dir.path()).expect("reader"),
            snapshot,
            OpenOptions {
                residency,
                ..OpenOptions::default()
            },
            bytes,
            |_, _| true,
        )
    };
    assert!(matches!(
        open(Some(1), Residency::Full, 1),
        Err(indicis::Error::Limit)
    ));
    assert!(open(Some(1), Residency::Lazy, 1).is_ok());
    let mut fixed = open(Some(1), Residency::Full, 4096).expect("snapshot");
    let mut live = open(None, Residency::Full, 4096).expect("live");
    db.commit(
        1,
        Changes {
            records: vec![Record::new("a", "2", "z".repeat(8192))],
            delete: vec![],
        },
    )
    .expect("commit");
    assert_eq!(fixed.refresh().expect("fixed"), 1);
    for _ in 0..2 {
        assert!(matches!(live.refresh(), Err(indicis::Error::Limit)));
        assert_eq!(live.generation(), 1);
        assert_eq!(
            live.search(&Request::literal("one"))
                .expect("prior view")
                .total,
            1
        );
    }
    assert_eq!(
        open(None, Residency::Full, 0)
            .expect("default")
            .generation(),
        2
    );

    db.commit(
        2,
        Changes {
            records: vec![Record::new("a", "2", "two")],
            delete: vec![],
        },
    )
    .expect("repair");
    assert_eq!(live.refresh().expect("recover"), 3);
    assert_eq!(
        live.search(&Request::literal("two"))
            .expect("latest view")
            .total,
        1
    );
}

#[test]
fn revoked_full_view_stays_closed_on_failed_refresh() -> Result<(), indicis::Error> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().expect("directory");
    let mut db = Database::import(
        FileStore::open(dir.path())?,
        Weights::default(),
        Options::default(),
        vec![Record::new("n", "1", "one")],
    )?;
    let denied = Arc::new(AtomicBool::new(false));
    let policy = Arc::clone(&denied);
    let mut live = CollectionReader::open_with_decoded_limit(
        FileStore::open_readonly(dir.path())?,
        None,
        OpenOptions {
            residency: Residency::Full,
            ..OpenOptions::default()
        },
        4096,
        move |_, id| id != "1" || !policy.load(Ordering::Relaxed),
    )?;
    denied.store(true, Ordering::Relaxed);
    db.commit(
        1,
        Changes {
            records: vec![Record::new("n", "2", "x".repeat(8192))],
            delete: vec![],
        },
    )?;
    for _ in 0..2 {
        assert_eq!(live.refresh(), Err(indicis::Error::Limit));
        assert!(matches!(
            live.search(&Request::literal("one")),
            Err(indicis::Error::Cancelled)
        ));
    }
    db.commit(
        2,
        Changes {
            records: vec![Record::new("n", "2", "two")],
            delete: vec![],
        },
    )?;
    assert_eq!(live.refresh()?, 3);
    assert_eq!(live.search(&Request::literal("one"))?.total, 0);
    assert_eq!(live.search(&Request::literal("two"))?.total, 1);
    Ok(())
}
