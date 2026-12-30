//! Reproducible synthetic primary key probe. Times exclude import and open.
use indicis::{
    CollectionReader, FileStore, Key, OpenOptions, Record, Residency, Weights, import_stream,
};
use std::time::Instant;
fn main() -> Result<(), indicis::Error> {
    if let Some(root) = std::env::args_os().nth(1) {
        let delay = std::env::args()
            .nth(2)
            .map_or(0, |s| s.parse().expect("microseconds"));
        return qualify(std::path::Path::new(&root), delay);
    }
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    let records = (0..16384).map(|i| Ok(Record::new("n", i.to_string(), format!("symbol {i}"))));
    import_stream(dir.path(), Weights::default(), records, tmp.path(), || {
        false
    })?;
    let keys: Vec<_> = (0..512)
        .map(|i| Key {
            namespace: "n".into(),
            id: (i * 31).to_string(),
        })
        .collect();
    let pack = tmp.path().join("snapshot.pack");
    let report = indicis::pack_snapshot(dir.path(), &pack, 1, || false)?;
    println!(
        "{} objects {} bytes packed {}",
        report.copied_objects,
        report.copied_bytes,
        pack.metadata().expect("pack").len()
    );
    let data = std::fs::read(&pack).expect("pack");
    for budget in [0, 16384] {
        let calls = std::cell::Cell::new(0u64);
        let host =
            indicis::snapshot_from_ranges_with_budget(data.len() as u64, budget, |pos, buf| {
                calls.set(calls.get() + 1);
                let offset = usize::try_from(pos).map_err(|_| indicis::Error::Limit)?;
                buf.copy_from_slice(&data[offset..offset + buf.len()]);
                Ok(())
            })?;
        let mut source = CollectionReader::open_snapshot(
            host,
            1,
            OpenOptions {
                residency: Residency::Lazy,
                ..OpenOptions::default()
            },
            |_, _| true,
        )?;
        for _ in 0..3 {
            let start = Instant::now();
            assert!(
                source
                    .lookup_many_until(&keys, &[], || false)?
                    .iter()
                    .all(Option::is_some)
            );
            println!(
                "host table budget {budget} batch {:?} calls {}",
                start.elapsed(),
                calls.replace(0)
            );
        }
    }
    for (source, table) in [
        (dir.path(), 0),
        (pack.as_path(), 0),
        (pack.as_path(), 16384),
    ] {
        println!("packed {} table {table}", source.is_file());
        for mode in [Residency::Lazy, Residency::Budgeted, Residency::Full] {
            let mut reader = CollectionReader::open_snapshot(
                FileStore::open_snapshot_with_budget(source, table)?,
                1,
                OpenOptions {
                    residency: mode,
                    budget: 8 << 20,
                    ..OpenOptions::default()
                },
                |_, _| true,
            )?;
            for _ in 0..3 {
                let t = Instant::now();
                for key in &keys {
                    assert!(reader.lookup_until(key, &[], || false)?.is_some());
                }
                println!("{mode:?} single {:?}", t.elapsed());
                let start = Instant::now();
                assert!(
                    reader
                        .lookup_many_until(&keys, &[], || false)?
                        .iter()
                        .all(Option::is_some)
                );
                println!("{mode:?} batch {:?}", start.elapsed());
            }
        }
    }
    Ok(())
}

// A caller-supplied directory lets the same workload exercise different
// volumes. The range host also models fixed latency per object-store request.
fn qualify(root: &std::path::Path, delay: u64) -> Result<(), indicis::Error> {
    use indicis::{PageLayout, SecondaryFields, build_secondary, configure_pages};
    for clustered in [false, true] {
        let dir = tempfile::tempdir_in(root).expect("store");
        let scratch = tempfile::tempdir_in(root).expect("scratch");
        let (cluster, number) = if clustered {
            ("path", "line")
        } else {
            ("", "")
        };
        let pages = PageLayout {
            bytes: 65536,
            cluster: cluster.into(),
            number: number.into(),
        };
        configure_pages(dir.path(), &pages)?;
        let records = (0..16384).map(|i| {
            let mut row = Record::new(
                "n",
                i.to_string(),
                format!("record {i} {}", "payload".repeat(48)),
            );
            row.fields
                .insert("path".into(), format!("file-{}", i % 128));
            row.numbers.insert("line".into(), i);
            Ok(row)
        });
        let start = Instant::now();
        import_stream(
            dir.path(),
            Weights::default(),
            records,
            scratch.path(),
            || false,
        )?;
        let import = start.elapsed();
        let index = scratch.path().join("locator");
        let start = Instant::now();
        let hash = build_secondary(dir.path(), &index, 1, &SecondaryFields::keys(), || false)?;
        let build = start.elapsed();
        let pack = scratch.path().join("snapshot.pack");
        indicis::pack_snapshot(dir.path(), &pack, 1, || false)?;
        let bytes = std::fs::read(&pack).expect("snapshot");
        println!(
            "clustered={clustered} import={import:?} locator_build={build:?} pack={} locator={}",
            bytes.len(),
            index.metadata().expect("index metadata").len()
        );
        for (name, count, stride) in [("point", 1, 1), ("scattered", 32, 503), ("file", 128, 128)] {
            let keys: Vec<_> = (0..count)
                .map(|n| Key {
                    namespace: "n".into(),
                    id: (n * stride + 37).to_string(),
                })
                .collect();
            for (locator, cache) in [(false, 0), (true, 0), (true, 256 << 10)] {
                let opts = OpenOptions {
                    residency: Residency::Automatic,
                    budget: cache,
                    ..Default::default()
                };
                let attach = locator.then_some((index.as_path(), hash.as_str()));
                println!("workload={name} locator={locator} cache={cache}");
                replay(
                    FileStore::open_snapshot_with_budget(&pack, 1 << 20)?,
                    opts.clone(),
                    attach,
                    &keys,
                    "file",
                )?;
                let calls = std::cell::Cell::new(0u64);
                let traffic = std::cell::Cell::new(0usize);
                let host = indicis::snapshot_with_range_observer(
                    bytes.len() as u64,
                    1 << 20,
                    0,
                    |pos, out| {
                        if delay != 0 {
                            std::thread::sleep(std::time::Duration::from_micros(delay));
                        }
                        let off = usize::try_from(pos).map_err(|_| indicis::Error::Limit)?;
                        out.copy_from_slice(&bytes[off..off + out.len()]);
                        Ok(())
                    },
                    |r| {
                        calls.set(calls.get() + u64::from(r.fetched > 0));
                        traffic.set(traffic.get() + r.fetched);
                    },
                )?;
                replay(host, opts, attach, &keys, "ranges")?;
                println!(
                    "host calls={} bytes={} delay_us={delay}",
                    calls.get(),
                    traffic.get()
                );
            }
        }
    }
    Ok(())
}

fn replay(
    store: impl indicis::Storage,
    opts: OpenOptions,
    index: Option<(&std::path::Path, &str)>,
    keys: &[Key],
    label: &str,
) -> Result<(), indicis::Error> {
    let start = Instant::now();
    let mut reader = CollectionReader::open_snapshot(store, 1, opts, |_, _| true)?;
    if let Some((file, hash)) = index {
        reader.attach_secondary(file, indicis::SecondaryFields::keys(), hash, || false)?;
    }
    let open = start.elapsed();
    let mut times = Vec::new();
    for trial in 0..6 {
        let t = Instant::now();
        let (rows, d) = reader.lookup_many_with_diagnostics_until(keys, &[], || false)?;
        let elapsed = t.elapsed();
        assert_eq!(rows.len(), keys.len());
        assert!(rows.iter().all(Option::is_some));
        if trial > 0 {
            times.push(elapsed);
        }
        let d = d.expect("paged counters");
        if trial == 0 || trial == 5 {
            println!(
                "{label} open={open:?} trial={trial} query={elapsed:?} primary_reads={} primary_bytes={} decoded={} locator_bytes={} unmatched={} examined={} hits={} grouped={}",
                d.primary_reads,
                d.encoded_bytes,
                d.decoded,
                d.locator_bytes,
                d.unmatched_bytes,
                d.rows_examined,
                d.hits,
                d.grouped_blocks
            );
        }
    }
    times.sort_unstable();
    println!("{label} warm_median={:?}", times[2]);
    Ok(())
}
