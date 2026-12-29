//! Private scratch counters and a reproducible full v4 import/reopen check.
use super::*;
use crate::{FieldPolicy, Kind};
use std::{fs, time::Instant};

fn record(i: usize) -> Record {
    let id = format!("{i:016}");
    let mut row = Record::new("references", id.clone(), id);
    let payload = format!(
        r#"{{"path":"drivers/net/group_{}/file_{}.c","name":"symbol_{}","kind":"call","line":{},"column":{},"id":"{:016}","target":"target_{}","scope":"scope_{}","source":"source_{}"}}"#,
        i % 113,
        i % 29879,
        i % 19191,
        i % 3000,
        i % 101,
        i,
        i % 2399,
        i % 7309,
        i % 981
    );
    row.fields.insert("payload".into(), payload);
    row
}

fn size(p: &Path) -> u64 {
    if p.is_file() {
        return p.metadata().expect("metadata").len();
    }
    fs::read_dir(p)
        .expect("store")
        .map(|d| size(&d.expect("entry").path()))
        .sum()
}

#[test]
#[ignore = "scale test, use a private disk-backed TMPDIR"]
fn stream_import_capacity() -> Result<(), Error> {
    let n =
        std::env::var("INDICIS_PROBE_ROWS").map_or(100_000, |v| v.parse::<usize>().expect("rows"));
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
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
    let weights = Weights {
        policy: Some(
            [
                ("text".into(), field(Kind::Text)),
                ("payload".into(), field(Kind::Keyword)),
            ]
            .into(),
        ),
        ..Weights::default()
    };
    let input = (0..n).map(|i| Ok(record(i)));
    let io = || {
        fs::read_to_string("/proc/self/io")
            .ok()?
            .lines()
            .find_map(|l| l.strip_prefix("write_bytes: ")?.parse::<u64>().ok())
    };
    crate::external::frames::SCRATCH.take();
    let before = io();
    let start = Instant::now();
    crate::configure_block_rows(dir.path(), 128)?;
    let generation =
        import_stream_with_leaf_rows(dir.path(), weights, input, tmp.path(), 4096, || false)?;
    let elapsed = start.elapsed();
    let writes = io().zip(before).map(|(a, b)| a.saturating_sub(b));
    let high_water = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let rss = high_water.lines().find(|s| s.starts_with("VmHWM"));
    eprintln!(
        "rows={n} time={elapsed:?} writes={writes:?} rss={rss:?} retained={} {:?}",
        size(dir.path()),
        crate::external::frames::SCRATCH.take()
    );
    let mut db = Database::open(FileStore::open(dir.path())?, Options::default())?;
    let mut seen = vec![false; n];
    let count = db.walk_records(
        generation,
        || false,
        |r| {
            let i = r.id.parse::<usize>().expect("id");
            assert!(!seen[i]);
            seen[i] = true;
            assert_eq!(
                serde_json::to_vec(r).expect("actual"),
                serde_json::to_vec(&record(i)).expect("expected")
            );
            Ok(())
        },
    )?;
    assert_eq!(count, n);
    assert!(seen.into_iter().all(|v| v));
    Ok(())
}
