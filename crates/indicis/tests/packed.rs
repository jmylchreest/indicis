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

#[test]
fn pinned_replicas_retry_only_storage_failures() {
    use std::cell::Cell;
    let src = tempfile::tempdir().expect("source");
    let tmp = tempfile::tempdir().expect("temp");
    let pack = tmp.path().join("data");
    import_stream(
        src.path(),
        Weights::default(),
        [Ok(Record::new("n", "1", "hello"))],
        tmp.path(),
        || false,
    )
    .expect("import");
    let digest = pack_snapshot(src.path(), &pack, 1, || false)
        .expect("pack")
        .root_digest;
    let data = std::fs::read(pack).expect("data");
    let a = Cell::new(None);
    let b = Cell::new(None);
    let reads = Cell::new([0, 0]);
    let source = |i: usize| {
        let failure = [&a, &b][i];
        let reads = &reads;
        let bytes = &data;
        indicis::snapshot_from_ranges(data.len() as u64, move |pos, out| {
            let mut counts = reads.get();
            counts[i] += 1;
            reads.set(counts);
            if let Some(error) = failure.get() {
                return Err(error);
            }
            let offset = usize::try_from(pos).expect("offset");
            out.copy_from_slice(&bytes[offset..offset + out.len()]);
            Ok(())
        })
        .expect("provider")
    };
    let open = |pin: &str| indicis::snapshot_replicas(vec![source(0), source(1)], 1, pin);
    assert!(open(&"0".repeat(64)).is_err());
    let mut reader = CollectionReader::open_snapshot(
        open(&digest).expect("replicas"),
        1,
        OpenOptions {
            residency: indicis::Residency::Lazy,
            ..OpenOptions::default()
        },
        |_, _| true,
    )
    .expect("reader");
    let q = Request::literal("hello");
    a.set(Some(Error::Unavailable));
    assert_eq!(reader.search(&q).expect("retry").total, 1);
    let first = reads.get()[0];
    reader.trim();
    assert_eq!(reader.search(&q).expect("sticky").total, 1);
    assert_eq!(reads.get()[0], first);
    reader.trim();
    b.set(Some(Error::Invalid));
    assert!(reader.search(&q).is_err());
    a.set(None);
    assert_eq!(reader.search(&q).expect("heal").total, 1);
    reader.trim();
    a.set(Some(Error::Cancelled));
    b.set(None);
    assert!(matches!(reader.search(&q), Err(Error::Cancelled)));
}

#[test]
fn audit_pack_rejects_damage_and_stops_on_cancel() {
    let src = tempfile::tempdir().expect("source");
    let tmp = tempfile::tempdir().expect("scratch");
    let pack = tmp.path().join("records");
    import_stream(
        src.path(),
        Weights::default(),
        (0..128).map(|id| Ok(Record::new("n", id.to_string(), "sample"))),
        tmp.path(),
        || false,
    )
    .expect("import");
    pack_snapshot(src.path(), &pack, 1, || false).expect("pack");
    let walk = |n, stop| {
        indicis::walk_snapshot(
            FileStore::open_snapshot_source(&pack)?,
            n,
            || stop,
            |row| {
                assert_eq!(row.text, "sample");
                Ok(())
            },
        )
    };
    assert_eq!(walk(1, false), Ok(128));
    assert_eq!(walk(1, true), Err(Error::Cancelled));
    assert_eq!(walk(0, false), Err(Error::Invalid));
    let mut data = std::fs::read(&pack).expect("read");
    data[0] ^= 1;
    std::fs::write(&pack, data).expect("damage");
    assert!(walk(1, false).is_err());
}

#[test]
fn planned_reads_verify_every_member_and_report_ranges() -> Result<(), Error> {
    use std::cell::Cell;
    let src = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    indicis::configure_block_rows(src.path(), 8)?;
    let input = (0..2048).map(|i| Ok(Record::new("n", i.to_string(), format!("value {i}"))));
    import_stream(src.path(), Weights::default(), input, tmp.path(), || false)?;
    let path = tmp.path().join("pack");
    pack_snapshot(src.path(), &path, 1, || false)?;
    let bytes = std::fs::read(path).expect("snapshot bytes");
    let keys: Vec<_> = (0..2048)
        .map(|i| indicis::Key {
            namespace: "n".into(),
            id: i.to_string(),
        })
        .collect();
    let run = |table, window, damage| -> Result<_, Error> {
        let fetched = Cell::new(0);
        let observed = Cell::new(0);
        let prefetch = Cell::new(0);
        let host = indicis::snapshot_with_range_observer(
            bytes.len() as u64,
            table,
            window,
            |at, b| {
                let off = usize::try_from(at).expect("pack offset");
                b.copy_from_slice(&bytes[off..off + b.len()]);
                fetched.set(fetched.get() + b.len());
                if damage && off == 0 {
                    *b.last_mut().expect("nonempty payload") ^= 1;
                }
                Ok(())
            },
            |e| {
                observed.set(observed.get() + e.fetched);
                prefetch.set(prefetch.get() + e.prefetched);
                assert!(e.fetched == 0 || e.fetched == e.requested + e.prefetched);
            },
        )?;
        let mut reader =
            CollectionReader::open_snapshot(host, 1, OpenOptions::default(), |_, id| id != "2")?;
        let (rows, d) = reader.lookup_many_with_diagnostics_until(&keys, &[], || false)?;
        assert!(
            rows.iter()
                .enumerate()
                .all(|(i, v)| v.is_some() == (i != 2))
        );
        assert_eq!(fetched.get(), observed.get());
        assert_eq!(prefetch.get() > 0, window > 0);
        Ok(d.expect("paged counters"))
    };
    let plain = run(0, 0, false)?;
    let grouped = run(1 << 20, 0, false)?;
    assert_eq!(plain.primary_reads, plain.misses);
    assert_eq!(plain.encoded_bytes, grouped.encoded_bytes);
    assert!(grouped.grouped_blocks > 0 && grouped.primary_reads < plain.primary_reads);
    assert!(matches!(run(1 << 20, 0, true), Err(Error::Invalid)));
    run(1 << 20, 4096, false)?;
    Ok(())
}

#[test]
fn measured_layout_obeys_peak_and_ties() {
    use indicis::{LayoutTrial, recommend_layout};
    let mut trials = [
        LayoutTrial {
            keys: 32,
            peak_bytes: 256,
            elapsed_ns: 10,
            transfer_bytes: 500,
            ..Default::default()
        },
        LayoutTrial {
            keys: 32,
            peak_bytes: 512,
            elapsed_ns: 10,
            transfer_bytes: 300,
            locator: true,
            ..Default::default()
        },
    ];
    assert!(
        recommend_layout(&trials, 512)
            .expect("unconstrained")
            .locator
    );
    assert!(!recommend_layout(&trials, 256).expect("constrained").locator);
    assert!(matches!(recommend_layout(&trials, 10), Err(Error::Limit)));
    trials[1].keys = 12;
    assert!(matches!(
        recommend_layout(&trials, 512),
        Err(Error::Invalid)
    ));
}
