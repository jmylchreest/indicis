//! Packed snapshots retain the verified generation and reject damaged data.
use indicis::{
    CollectionReader, Error, FileStore, OpenOptions, Record, Request, Weights, import_stream,
    pack_snapshot,
};
#[test]
fn pack_integrity() {
    let src = tempfile::tempdir().expect("src");
    let tmp = tempfile::tempdir().expect("tmp");
    let pack = tmp.path().join("test.pack");
    import_stream(
        src.path(),
        Weights::default(),
        [Ok(Record::new("n", "1", "hello"))],
        tmp.path(),
        || false,
    )
    .expect("import");
    let write = |stop| pack_snapshot(src.path(), &pack, 1, || stop);
    assert!(matches!(write(true), Err(Error::Cancelled)));
    assert!(!pack.exists());
    write(false).expect("pack");
    assert!(matches!(write(false), Err(Error::AlreadyExists)));
    let search = |budget| {
        let mut reader = CollectionReader::open_snapshot(
            FileStore::open_snapshot_with_budget(&pack, budget)?,
            1,
            OpenOptions::default(),
            |_, _| true,
        )?;
        reader.search(&Request::literal("hello"))
    };
    for budget in [0, 1, 16384] {
        assert_eq!(search(budget).expect("read").total, 1);
    }
    let mut bytes = std::fs::read(&pack).expect("read");
    for window in [0, 32, 65536] {
        let provider =
            indicis::snapshot_with_read_ahead(bytes.len() as u64, 4096, window, |pos, out| {
                let offset = usize::try_from(pos).expect("offset");
                out.copy_from_slice(&bytes[offset..offset + out.len()]);
                Ok(())
            })
            .expect("provider");
        let mut reader =
            CollectionReader::open_snapshot(provider, 1, OpenOptions::default(), |_, _| true)
                .expect("reader");
        assert_eq!(
            reader
                .search(&Request::literal("hello"))
                .expect("search")
                .total,
            1
        );
    }
    bytes[0] ^= 1;
    std::fs::write(&pack, &bytes).expect("damage");
    for budget in [0, 16384] {
        assert!(search(budget).is_err());
    }
    std::fs::write(&pack, &bytes[..12]).expect("truncate");
    for budget in [0, 16384] {
        assert!(search(budget).is_err());
    }
}

#[test]
fn provider_propagates_failed_reads() {
    assert!(matches!(
        indicis::snapshot_from_ranges(15, |_, _| panic!("short pack")),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        indicis::snapshot_from_ranges(64, |offset, data| {
            assert_eq!(offset, 48);
            assert_eq!(data.len(), 16);
            Err(Error::Cancelled)
        }),
        Err(Error::Cancelled)
    ));
}
