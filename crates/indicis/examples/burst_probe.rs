//! Measure checkpoint construction for independent or repeated change groups.
//! Arguments are workload, number of groups, groups per checkpoint and order.
use indicis::{
    Changes, CheckpointLayout, CollectionReader, Database, Error, FileStore, GroupOptions,
    GroupPolicy, GroupWriter, Key, OpenOptions, Options, Record, Request, Weights,
    configure_block_rows, import_stream, range_root, recover_ranges, verify_snapshot,
};
use std::{
    collections::BTreeSet,
    path::Path,
    time::{Duration, Instant},
};

const ROWS: usize = 65536;
fn row(id: usize, revision: usize) -> Record {
    Record::new(
        "n",
        format!("{id:06}"),
        format!(
            "record-{id:06} revision {revision:06} {}",
            "payload ".repeat(12)
        ),
    )
}

struct Edit {
    slot: u64,
    old: usize,
    new: Option<usize>,
    revision: usize,
}

fn workload(kind: &str, n: usize, grouped: bool) -> (Vec<Edit>, Vec<Option<usize>>) {
    let mut expected = vec![Some(0); ROWS];
    expected.resize(2 * ROWS, None);
    let mut edits = Vec::new();
    for i in 0..n {
        let action = if kind == "mixed" {
            ["stable", "churn", "delete", "skew"][i % 4]
        } else {
            kind
        };
        let old = if action == "skew" {
            i % 64
        } else {
            64 + (i * 7919) % (ROWS - 64)
        };
        let slot = range_root("n", &format!("{old:06}"));
        let new = match action {
            "stable" | "skew" => Some(old),
            "churn" => Some(old + ROWS),
            "delete" => None,
            _ => panic!("expected stable, churn, delete, skew or mixed"),
        };
        expected[old] = None;
        if let Some(id) = new {
            expected[id] = Some(i + 1);
        }
        edits.push(Edit {
            slot,
            old,
            new,
            revision: i + 1,
        });
    }
    // New churn IDs live in a separate domain. A stable sort preserves
    // repeated writes to one key. Never reorder arbitrary dependent batches.
    if grouped {
        edits.sort_by_key(|e| e.slot);
    }
    (edits, expected)
}

fn writer(path: &Path) -> Result<GroupWriter, Error> {
    GroupWriter::open_with_layout(
        path,
        1,
        GroupOptions {
            requests: 1,
            bytes: 8 << 20,
            delay: Duration::ZERO,
            policy: GroupPolicy::AsyncCheckpointed {
                batches: 1,
                bytes: 8 << 20,
                interval: Duration::from_secs(30),
            },
        },
        true,
        CheckpointLayout {
            parallel: false,
            packed: true,
        },
    )
}

fn changes(batch: &[Edit], slots: &mut BTreeSet<u64>) -> Changes {
    let mut out = Changes::default();
    for e in batch {
        slots.insert(e.slot);
        if e.new != Some(e.old) {
            out.delete.push(Key {
                namespace: "n".into(),
                id: format!("{:06}", e.old),
            });
        }
        if let Some(id) = e.new {
            let r = row(id, e.revision);
            slots.insert(range_root("n", &r.id));
            out.records.push(r);
        }
    }
    out
}

fn verify(path: &Path, head: u64, mut expected: Vec<Option<usize>>) -> Result<(), Error> {
    assert_eq!(recover_ranges(path, || false)?, head);
    verify_snapshot(path, head, || false)?;
    let mut db = Database::open(FileStore::open(path)?, Options::default())?;
    db.walk_records(
        head,
        || false,
        |r| {
            let id = r.id.parse::<usize>().expect("numeric");
            let revision = expected[id].take().expect("unexpected record");
            assert_eq!(r.text, row(id, revision).text);
            Ok(())
        },
    )?;
    assert!(expected.iter().all(Option::is_none));
    Ok(())
}

// Packed objects have multiple directory entries for one file.
#[cfg(unix)]
fn retained(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let mut seen = BTreeSet::new();
    let mut bytes = 0u64;
    for entry in std::fs::read_dir(path).expect("list") {
        let m = entry.expect("entry").metadata().expect("metadata");
        if m.is_file() && seen.insert((m.dev(), m.ino())) {
            bytes = bytes.checked_add(m.len())?;
        }
    }
    Some(bytes)
}
#[cfg(not(unix))]
fn retained(_: &Path) -> Option<u64> {
    None
}

fn main() -> Result<(), Error> {
    let args: Vec<_> = std::env::args().collect();
    let [_, kind, n, batch, order] = args.as_slice() else {
        panic!("workload groups checkpoint order")
    };
    let n = n.parse::<usize>().expect("groups");
    let batch = batch.parse::<usize>().expect("checkpoint");
    assert!((1..=10000).contains(&n) && batch > 0 && matches!(order.as_str(), "input" | "prefix"));
    let (edits, expected) = workload(kind, n, order == "prefix");
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    configure_block_rows(path, 128)?;
    import_stream(
        path,
        Weights::default(),
        (0..ROWS).map(|i| Ok(row(i, 0))),
        tmp.path(),
        || false,
    )?;
    verify_snapshot(path, 1, || false)?;
    let mut pinned = CollectionReader::open_snapshot(
        FileStore::open_snapshot_source(path)?,
        1,
        OpenOptions::default(),
        |_, _| true,
    )?;
    let before = retained(path);
    let w = writer(path)?;
    let mut slots = BTreeSet::new();
    let mut logical = 0;
    let mut elapsed = Duration::ZERO;
    let mut head = 1;
    let mut visits = 0;
    for part in edits.chunks(batch) {
        let mut touched = BTreeSet::new();
        let update = changes(part, &mut touched);
        visits += touched.len();
        slots.extend(touched);
        logical += serde_json::to_vec(&update).expect("encode").len();
        let start = Instant::now();
        head = w.commit(update)?;
        assert_eq!(w.flush()?, head);
        elapsed += start.elapsed();
    }
    let stats = w.stats();
    assert_eq!(stats.leaf_visits, visits as u64);
    drop(w);
    let growth = retained(path).zip(before).map(|(after, base)| after - base);
    let query = Request::literal("record-000000");
    assert_eq!(pinned.search(&query)?.total, 1);
    let mut reader = CollectionReader::open_snapshot(
        FileStore::open_snapshot_source(path)?,
        head,
        OpenOptions::default(),
        |_, _| true,
    )?;
    assert_eq!(
        reader.search(&query)?.total,
        usize::from(expected[0].is_some())
    );
    reader.trim();
    let mut reads = Vec::new();
    for i in 0..101 {
        let id = (i * 7919) % ROWS;
        let key = Key {
            namespace: "n".into(),
            id: format!("{id:06}"),
        };
        let start = Instant::now();
        let got = reader.lookup_until(&key, &[], || false)?;
        reads.push(start.elapsed().as_micros());
        assert_eq!(got.is_some(), expected[id].is_some());
    }
    reads.sort_unstable();
    drop(reader);
    drop(pinned);
    verify(path, head, expected)?;
    println!(
        "{}",
        serde_json::json!({
            "kind":kind, "groups":n, "batch":batch, "order":order, "leaves":slots.len(),
            "logical":logical, "retained_growth":growth, "elapsed_ms":elapsed.as_millis(),
            "read_us":reads[50], "read_p95_us":reads[95], "stats":stats
        })
    );
    Ok(())
}
