//! Isolate relocation from checkpoint creation and collection.
use super::{FileStore, catalog, compact_packs, compact_packs_step, fs, io};
use crate::{Error, Storage, engine::durable::object};
use serde_json::json;
use std::{io::Write, path::Path, time::Instant};

fn setting(name: &str, default: u64) -> u64 {
    let value = std::env::var(name).map_or(default, |s| s.parse().expect("positive integer"));
    assert!(value > 0);
    value
}

fn fixture(path: &Path, count: u64) -> Result<Vec<String>, Error> {
    let mut store = FileStore::open(path)?;
    store.begin_packed();
    let mut live = Vec::new();
    let mut changes = catalog::Changes::new();
    // Model one or two surviving objects and one retired object per partial pack.
    let mut seed = 1_u64;
    let mut payload = |size: usize| {
        let mut bytes = vec![0; size];
        for chunk in bytes.as_chunks_mut::<8>().0 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            chunk.copy_from_slice(&seed.to_le_bytes());
        }
        (object(&bytes), bytes)
    };
    // Scale the reported mix of 9,463 live members across 6,798 partial packs.
    for i in 0..count {
        let mut rows = vec![payload(87_750)];
        if i * 2665 / 6798 != (i + 1) * 2665 / 6798 {
            rows.push(payload(80));
        }
        live.extend(rows.iter().map(|(name, _)| name.clone()));
        let (retired, data) = payload(136_100);
        rows.push((retired.clone(), data));
        let members: Vec<_> = rows
            .iter()
            .map(|(n, b)| (n.clone(), b.as_slice()))
            .collect();
        store.install_pack(&members, &mut changes, &|| false)?;
        changes.remove(&catalog::key(&retired)?);
        if changes.len() >= catalog::MAX {
            catalog::apply(&store, std::mem::take(&mut changes))?;
        }
    }
    catalog::apply(&store, changes)?;
    // Unaffected packs also contribute entries to the locator.
    for _ in 0..count {
        let (name, bytes) = payload(64);
        store.create(&name, &bytes)?;
        live.push(name);
    }
    store.finish_objects(true)?;
    Ok(live)
}

// The fixture contains only ordinary, independent files in one directory.
fn footprint(path: &Path) -> Result<serde_json::Value, Error> {
    let mut bytes = 0;
    #[cfg(unix)]
    let mut allocated = 0;
    for item in fs::read_dir(path).map_err(io)? {
        let meta = item.map_err(io)?.metadata().map_err(io)?;
        bytes += meta.len();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            allocated += meta.blocks() * 512;
        }
    }
    #[cfg(not(unix))]
    let allocated: Option<u64> = None;
    Ok(json!({"bytes": bytes, "allocated_bytes": allocated}))
}

fn counter(data: &str, field: &str) -> Option<u64> {
    data.lines().find_map(|line| {
        line.strip_prefix(field)?
            .split_ascii_whitespace()
            .next()?
            .parse()
            .ok()
    })
}

fn process_io() -> String {
    fs::read_to_string("/proc/self/io").unwrap_or_default()
}

fn delta(before: &str, after: &str) -> serde_json::Value {
    let change = |key| counter(after, key)?.checked_sub(counter(before, key)?);
    json!({
        "rchar": change("rchar:"),
        "read_bytes": change("read_bytes:"),
        "write_bytes": change("write_bytes:"),
    })
}

#[test]
#[ignore = "writes a synthetic post-collection store and measures syncs"]
fn pack_churn_probe() -> Result<(), Error> {
    let count = setting("INDICIS_PACKS", 512);
    let budget = setting("INDICIS_STEP", 256);
    let dir = tempfile::tempdir().map_err(io)?;
    let path = dir.path();
    let initial = process_io();
    let live = fixture(path, count)?;
    let original = footprint(path)?;
    let mut names: Vec<_> = fs::read_dir(path)
        .map_err(io)?
        .map(|f| f.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let plan = compact_packs(path, &names, false, || false)?;
    assert_eq!(plan.packs, count);
    let before = process_io();
    let mut totals = crate::PackCompaction::default();
    let (mut locator, mut files, mut dirs) = (0, 0, 0);
    let mut times = vec![];
    let start = Instant::now();
    for mut part in names.chunks(256) {
        while !part.is_empty() {
            let tick = Instant::now();
            let step = compact_packs_step(path, part, budget, || false)?;
            times.push(tick.elapsed());
            assert!(step.consumed > 0 && step.report.packs <= budget);
            part = &part[step.consumed..];
            totals.packs += step.report.packs;
            totals.members += step.report.members;
            totals.before_bytes += step.report.before_bytes;
            totals.after_bytes += step.report.after_bytes;
            locator += step.locator_bytes;
            files += step.file_syncs;
            dirs += step.directory_syncs;
        }
    }
    let elapsed = start.elapsed();
    let after = process_io();
    assert_eq!(totals, plan);
    let store = FileStore::open_readonly(path)?;
    for name in live {
        assert_eq!(object(&store.get(&name)?), name);
    }
    let final_io = process_io();
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    times.sort_unstable();
    let report = json!({
        "compaction": totals, "step": budget, "locator_bytes": locator,
        "file_syncs": files, "directory_syncs": dirs,
        "step_io": delta(&before, &after), "total_io": delta(&initial, &final_io),
        "before": original, "retained": footprint(path)?,
        "peak_rss_kib": counter(&status, "VmHWM:"),
        "wall_us": elapsed.as_micros(), "calls": times.len(),
        "p50_us": times[times.len() / 2].as_micros(),
        "p95_us": times[times.len() * 95 / 100].as_micros(),
        "p99_us": times[times.len() * 99 / 100].as_micros(),
    });
    let mut output = std::io::stdout().lock();
    serde_json::to_writer(&mut output, &report).map_err(io)?;
    output.write_all(b"\n").map_err(io)
}
