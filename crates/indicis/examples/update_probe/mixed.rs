//! Rotate maintenance across independent stores to respect the writer lease.
use indicis::{
    CheckpointLayout, CollectionReader, Database, Error, FileStore, GroupOptions, GroupPolicy,
    GroupWriter, Key, OpenOptions, Options, Record, Residency, Storage, Weights, compact_packs,
    import_stream_with_leaf_rows, verify_snapshot,
};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

const ROWS: usize = 16384;

struct Maintenance {
    removed: usize,
    packs: u64,
    collect: Duration,
    compact: Duration,
}
fn compact(path: &Path, mut names: &[String], busy: Option<Receiver<()>>) -> Result<u64, Error> {
    let mut packs = 0;
    if let Some(idle) = busy {
        while !names.is_empty()
            && idle.recv_timeout(Duration::from_millis(100)) == Err(RecvTimeoutError::Timeout)
        {
            let step =
                indicis::compact_packs_step(path, &names[..names.len().min(256)], 1, || false)?;
            assert!((1..=256).contains(&step.consumed) && step.report.packs <= 1);
            packs += step.report.packs;
            names = &names[step.consumed..];
        }
    }
    Ok(packs + compact_packs(path, names, true, || false)?.packs)
}

fn maintain(path: &Path, head: u64, busy: Option<Receiver<()>>) -> Result<Maintenance, Error> {
    let start = Instant::now();
    let mut db = Database::open(FileStore::open(path)?, Options::default())?;
    let removed = db.collect(head, 1, true)?;
    drop(db);
    let collect = start.elapsed();
    let start = Instant::now();
    let names = FileStore::open_readonly(path)?.list()?;
    let packs = compact(path, &names, busy)?;
    Ok(Maintenance {
        removed,
        packs,
        collect,
        compact: start.elapsed(),
    })
}

fn reads(path: &Path, head: u64) -> Result<Vec<Duration>, Error> {
    let mut reader = CollectionReader::open_snapshot(
        FileStore::open_readonly(path)?,
        head,
        OpenOptions {
            residency: Residency::Lazy,
            ..OpenOptions::default()
        },
        |_, _| true,
    )?;
    let mut samples = Vec::new();
    for i in 0..64 {
        let key = Key {
            namespace: "n".into(),
            id: (i * 797 % ROWS).to_string(),
        };
        let start = Instant::now();
        assert!(reader.lookup_until(&key, &[], || false)?.is_some());
        samples.push(start.elapsed());
        thread::sleep(Duration::from_millis(1));
    }
    Ok(samples)
}

fn writer(path: &Path, head: u64) -> Result<GroupWriter, Error> {
    GroupWriter::open_adaptive(
        path,
        head,
        GroupOptions {
            requests: 4,
            bytes: 1 << 20,
            delay: Duration::from_millis(1),
            policy: GroupPolicy::AsyncCheckpointed {
                batches: 8,
                bytes: 8 << 20,
                interval: Duration::from_secs(1),
            },
        },
        false,
        CheckpointLayout {
            parallel: false,
            packed: true,
        },
    )
}

fn report(label: &str, times: &mut [Duration]) {
    times.sort_unstable();
    let quantile = |p: usize| times[(times.len() * p).div_ceil(100) - 1];
    println!(
        "{label} {} p50 {:?} p95 {:?} p99 {:?} max {:?}",
        times.len(),
        quantile(50),
        quantile(95),
        quantile(99),
        quantile(100)
    );
}

fn seed(path: &Path) -> Result<(), Error> {
    let scratch = tempfile::tempdir().expect("scratch");
    import_stream_with_leaf_rows(
        path,
        Weights::default(),
        (0..ROWS).map(|i| Ok(Record::new("n", i.to_string(), "seed"))),
        scratch.path(),
        128,
        || false,
    )?;
    #[cfg(unix)]
    super::footprint(path);
    Ok(())
}

pub fn run(paced: bool) -> Result<(), Error> {
    let dirs = [
        tempfile::tempdir().expect("first"),
        tempfile::tempdir().expect("second"),
    ];
    let paths = dirs.each_ref().map(tempfile::TempDir::path);
    let mut heads = [1, 1];
    let mut expected = paths.map(|_| vec![String::from("seed"); ROWS]);
    for path in paths {
        seed(path)?;
    }
    let mut receipts = Vec::new();
    let mut admissions = Vec::new();
    let mut lookups = Vec::new();
    let mut packs = 0;
    let mut promotions = 0;
    let mut journal = 0;
    let start = Instant::now();
    for round in 0..32 {
        let w = round % 2;
        let m = 1 - w;
        let edits: Vec<_> = (0..128)
            .map(|i| {
                let id = if i % 2 == 0 {
                    i / 2 % 8
                } else {
                    (i * 797 + round * 113) % ROWS
                };
                let text = format!("{round} {i} {}", "x".repeat(1024));
                expected[w][id].clone_from(&text);
                Record::new("n", id.to_string(), text)
            })
            .collect();
        let _pins = [
            FileStore::open_readonly(paths[w])?.acquire_lease(heads[w])?,
            FileStore::open_readonly(paths[m])?.acquire_lease(heads[m])?,
        ];
        heads[w] = thread::scope(|scope| {
            let readers = [w, m].map(|i| scope.spawn(move || reads(paths[i], heads[i])));
            let (active, idle) = mpsc::channel::<()>();
            let maintenance =
                scope.spawn(move || maintain(paths[m], heads[m], paced.then_some(idle)));
            let group = writer(paths[w], heads[w])?;
            let (last, times, waits) = super::observe(&group, heads[w], &edits)?;
            drop(active);
            let slowest = times.iter().max().expect("receipts").as_micros();
            admissions.extend(waits);
            receipts.extend(times);
            assert_eq!(group.flush()?, last);
            let stats = group.stats();
            assert_eq!(stats.published, 128);
            promotions += stats.journal_promotions;
            journal += stats.journal_bytes;
            let work = maintenance.join().expect("maintenance")?;
            packs += work.packs;
            println!(
                "round {round} max_us {slowest} removed {} packs {} collect_us {} compact_us {} {}",
                work.removed,
                work.packs,
                work.collect.as_micros(),
                work.compact.as_micros(),
                serde_json::to_string(&stats).expect("stats")
            );
            for reader in readers {
                lookups.extend(reader.join().expect("reader")?);
            }
            Ok::<_, Error>(last)
        })?;
    }
    println!(
        "elapsed {:?} journal {journal} promotions {promotions}",
        start.elapsed()
    );
    report("admission", &mut admissions);
    report("receipt", &mut receipts);
    report("lookup", &mut lookups);
    for (i, path) in paths.into_iter().enumerate() {
        packs += maintain(path, heads[i], None)?.packs;
        verify_snapshot(path, heads[i], || false)?;
        let mut db = Database::open(FileStore::open(path)?, Options::default())?;
        assert_eq!(
            db.walk_records(
                heads[i],
                || false,
                |row| {
                    let id = row.id.parse::<usize>().expect("numeric id");
                    assert_eq!(row.text, std::mem::take(&mut expected[i][id]));
                    Ok(())
                }
            )?,
            ROWS
        );
        #[cfg(unix)]
        super::footprint(path);
    }
    println!("compacted {packs}");
    assert!(packs > 0);
    Ok(())
}
