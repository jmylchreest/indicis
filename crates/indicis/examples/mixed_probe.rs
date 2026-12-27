//! Run concurrent reads during online migration and sparse edits on a real filesystem.
use indicis::{
    Changes, CollectionReader, Error, FileStore, MemoryBudget, OpenOptions, PageLayout, Record,
    RepackBudget, Request, Weights, commit_ranges, configure_pages, import_stream, repack_range,
    verify_snapshot,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

fn report(kind: &str, mut times: Vec<Duration>) {
    times.sort_unstable();
    let n = times.len();
    let percentile = |p: usize| times[(n * p).div_ceil(100) - 1];
    println!(
        "{kind} count={n} p50={:?} p95={:?} p99={:?}",
        percentile(50),
        percentile(95),
        percentile(99)
    );
}
fn main() -> Result<(), Error> {
    let (steps, revisions) = arguments();
    let store = tempfile::tempdir().expect("store");
    let scratch = tempfile::tempdir().expect("scratch");
    let path = store.path();
    import_stream(
        path,
        Weights::default(),
        (0..8192).map(|n| Ok(row(n, "original"))),
        scratch.path(),
        || false,
    )?;
    let pool = Arc::new(MemoryBudget::new(4 << 20).with_workspace_limit(16 << 20));
    let options = OpenOptions {
        shared: Some(pool.clone()),
        budget: 4 << 20,
        workspace: 8 << 20,
        ..OpenOptions::default()
    };
    let mut pinned = CollectionReader::open_snapshot(
        FileStore::open_readonly(path)?,
        1,
        options.clone(),
        |_, _| true,
    )?;
    let mut live = CollectionReader::open(FileStore::open_readonly(path)?, options, |_, _| true)?;
    migrate(path)?;
    let stop = Arc::new(AtomicBool::new(false));
    let mut generation = 1;
    let mut writes = Vec::new();
    let mut repacks = Vec::new();
    let mut written = 0;
    std::thread::scope(|scope| -> Result<(), Error> {
        let reads = scope.spawn(|| -> Result<_, Error> {
            let q = Request::literal("original");
            let mut times = Vec::new();
            loop {
                let start = Instant::now();
                assert_eq!(pinned.search(&q)?.total, 8192);
                times.push(start.elapsed());
                if stop.load(Ordering::Acquire) {
                    return Ok(times);
                }
            }
        });
        let guard = Stop(stop.clone());
        let result = (|| -> Result<(), Error> {
            for i in 0..steps {
                let start = Instant::now();
                let key = if i % 2 == 0 { 0 } else { (i * 7919) % 8192 };
                generation = commit_ranges(
                    path,
                    generation,
                    Changes {
                        records: vec![replacement(key, i, revisions)],
                        delete: Vec::new(),
                    },
                    || false,
                )?;
                writes.push(start.elapsed());
                let start = Instant::now();
                let r = repack_range(
                    path,
                    generation,
                    (i % 32) as u64,
                    budget(),
                    scratch.path(),
                    || false,
                )?;
                generation = r.generation;
                written += r.written_bytes;
                repacks.push(start.elapsed());
                assert_eq!(live.refresh()?, generation);
                assert_eq!(
                    live.search(&Request::literal("updated"))?.total,
                    1 + i.div_ceil(2).min(4096)
                );
                assert!(pool.used() <= 4 << 20);
            }
            Ok(())
        })();
        drop(guard);
        report("pinned", reads.join().expect("reader")?);
        result
    })?;
    report("hot", writes.iter().step_by(2).copied().collect());
    report(
        "scattered",
        writes.iter().skip(1).step_by(2).copied().collect(),
    );
    report("commit", writes);
    report("repack", repacks);
    verify_snapshot(path, generation, || false)?;
    verify_snapshot(path, 1, || false)?;
    println!(
        "generation={generation} repacked_bytes={written} retained={} bytes",
        pool.used()
    );
    Ok(())
}

fn row(n: usize, text: &str) -> Record {
    let mut r = Record::new("events", n.to_string(), text);
    r.fields
        .insert("source".into(), format!("group-{}", n % 64));
    r.fields
        .insert("payload".into(), format!("{n:08}").repeat(32));
    r
}

struct Stop(Arc<AtomicBool>);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}
const fn budget() -> RepackBudget {
    RepackBudget {
        rows: 8192,
        bytes: 8 << 20,
        write_bytes: 8 << 20,
        workspace: 1 << 20,
        leaf_rows: 512,
    }
}

fn migrate(path: &std::path::Path) -> Result<(), Error> {
    configure_pages(
        path,
        &PageLayout {
            bytes: 16384,
            cluster: "source".into(),
            number: String::new(),
        },
    )
}

fn arguments() -> (usize, bool) {
    let steps: usize = std::env::args()
        .nth(1)
        .map_or(128, |s| s.parse().expect("steps"));
    assert!((32..=100_000).contains(&steps));
    let revisions = match std::env::args().nth(2).as_deref() {
        None => false,
        Some("revisions") => true,
        _ => panic!("expected mixed_probe [steps [revisions]]"),
    };
    (steps, revisions)
}

fn replacement(key: usize, step: usize, revisions: bool) -> Record {
    let mut r = row(key, "updated");
    // The original workload writes the identical hot value after step zero.
    // Vary a stored field to exercise actual rewrites without changing hit counts.
    if revisions {
        r.numbers.insert(
            "revision".into(),
            i64::try_from(step).expect("bounded steps"),
        );
    }
    r
}
