//! Measure checkpoint construction for independent or repeated change groups.
//! Arguments are workload, edit count, edits per checkpoint and order.
//! Pass `opaque` last to measure v4 byte records and simultaneous pinned reads.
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
fn row(id: usize, revision: usize, opaque: bool) -> Record {
    let mut record = Record::new(
        "n",
        format!("{id:06}"),
        format!(
            "record-{id:06} revision {revision:06} {}",
            "payload ".repeat(12)
        ),
    );
    if opaque {
        // Give each revision a deterministic, incompressible payload.
        let mut bits = ((id as u64) << 32) | (revision as u64 + 1);
        let mut data = vec![0; 4096];
        for bytes in data.as_chunks_mut::<8>().0 {
            bits ^= bits << 13;
            bits ^= bits >> 7;
            bits ^= bits << 17;
            bytes.copy_from_slice(&bits.to_le_bytes());
        }
        record.blobs.insert("data".into(), data);
    }
    record
}

struct Edit {
    slot: u64,
    old: usize,
    new: Option<usize>,
    revision: usize,
}

fn workload(kind: &str, n: usize, grouped: bool, rows: usize) -> (Vec<Edit>, Vec<Option<usize>>) {
    let mut expected = vec![Some(0); rows];
    expected.resize(2 * rows, None);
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
            64 + (i * 7919) % (rows - 64)
        };
        let slot = range_root("n", &format!("{old:06}"));
        let new = match action {
            "stable" | "skew" => Some(old),
            "churn" => Some(old + rows),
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

fn writer(path: &Path, batches: usize) -> Result<GroupWriter, Error> {
    GroupWriter::open_with_layout(
        path,
        1,
        GroupOptions {
            requests: 1,
            bytes: 8 << 20,
            delay: Duration::ZERO,
            policy: GroupPolicy::AsyncCheckpointed {
                batches,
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

fn changes(batch: &[Edit], slots: &mut BTreeSet<u64>, opaque: bool) -> Changes {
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
            let r = row(id, e.revision, opaque);
            slots.insert(range_root("n", &r.id));
            out.records.push(r);
        }
    }
    out
}

fn verify(
    path: &Path,
    head: u64,
    mut expected: Vec<Option<usize>>,
    opaque: bool,
) -> Result<(), Error> {
    assert_eq!(recover_ranges(path, || false)?, head);
    verify_snapshot(path, head, || false)?;
    let mut db = Database::open(FileStore::open(path)?, Options::default())?;
    db.walk_records(
        head,
        || false,
        |r| {
            let id = r.id.parse::<usize>().expect("numeric");
            let revision = expected[id].take().expect("unexpected record");
            let want = row(id, revision, opaque);
            assert_eq!(r.text, want.text);
            assert_eq!(r.namespace, want.namespace);
            assert_eq!(r.id, want.id);
            assert_eq!(r.blobs, want.blobs);
            assert_eq!(r.time, 0);
            assert!(r.fields.is_empty() && r.tags.is_empty() && r.metrics.is_empty());
            assert!(r.numbers.is_empty() && r.vectors.is_empty() && r.nulls.is_empty());
            Ok(())
        },
    )?;
    assert!(expected.iter().all(Option::is_none));
    Ok(())
}

// Deduplicate directory aliases when measuring older stores.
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
    let [_, kind, n, batch, order, extra @ ..] = args.as_slice() else {
        panic!("workload edits checkpoint order [opaque]")
    };
    let n = n.parse::<usize>().expect("groups");
    let batch = batch.parse::<usize>().expect("checkpoint");
    assert!((1..=10000).contains(&n) && batch > 0 && matches!(order.as_str(), "input" | "prefix"));
    if !extra.is_empty() {
        assert_eq!(extra, ["opaque"]);
        return opaque(kind, n, batch, order);
    }
    let (edits, expected) = workload(kind, n, order == "prefix", ROWS);
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    configure_block_rows(path, 128)?;
    import_stream(
        path,
        Weights::default(),
        (0..ROWS).map(|i| Ok(row(i, 0, false))),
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
    let w = writer(path, 1)?;
    let mut slots = BTreeSet::new();
    let mut logical = 0;
    let mut elapsed = Duration::ZERO;
    let mut head = 1;
    let mut visits = 0;
    for part in edits.chunks(batch) {
        let mut touched = BTreeSet::new();
        let update = changes(part, &mut touched, false);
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
    verify(path, head, expected, false)?;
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

const OPAQUE_ROWS: usize = 4096;
const GROUPS: usize = 8;

fn pinned_reads(
    mut reader: CollectionReader<FileStore>,
    running: &std::sync::mpsc::Receiver<()>,
) -> Result<Vec<u128>, Error> {
    let fields = ["data".into()];
    let mut times = Vec::new();
    loop {
        let id = (times.len() * 7919) % OPAQUE_ROWS;
        let key = Key {
            namespace: "n".into(),
            id: format!("{id:06}"),
        };
        let start = Instant::now();
        let got = reader
            .lookup_until(&key, &fields, || false)?
            .expect("retained row");
        times.push(start.elapsed().as_micros());
        let indicis::Value::Bytes(data) = &got["data"] else {
            panic!("missing payload")
        };
        assert_eq!(reader.generation(), 1);
        assert_eq!(data, &row(id, 0, true).blobs["data"]);
        if running.recv_timeout(Duration::from_millis(1))
            != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        {
            return Ok(times);
        }
    }
}

fn opaque(kind: &str, n: usize, batch: usize, order: &str) -> Result<(), Error> {
    use indicis::import_stream_with_leaf_rows;
    assert!(n <= OPAQUE_ROWS - 64 && n.is_multiple_of(batch) && batch.is_multiple_of(GROUPS));
    let (edits, expected) = workload(kind, n, order == "prefix", OPAQUE_ROWS);
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    let weights: Weights = serde_json::from_str(
        r#"{"policy":{"text":{"kind":"text"},"data":{"kind":"bytes","project":true}}}"#,
    )
    .expect("schema");
    configure_block_rows(path, 8)?;
    import_stream_with_leaf_rows(
        path,
        weights,
        (0..OPAQUE_ROWS).map(|i| Ok(row(i, 0, true))),
        tmp.path(),
        128,
        || false,
    )?;
    // The fixed snapshot API relies on its caller to retain referenced objects.
    let lease = FileStore::open_readonly(path)?.acquire_lease(1)?;
    let reader = CollectionReader::open_snapshot(
        FileStore::open_snapshot_source(path)?,
        1,
        OpenOptions {
            budget: 4 << 20,
            ..OpenOptions::default()
        },
        |_, _| true,
    )?;
    let before = retained(path);
    let open = Instant::now();
    let w = writer(path, GROUPS)?;
    let open_us = open.elapsed().as_micros();
    // Waiting for journal receipts keeps the publisher busy across checkpoints.
    let (head, elapsed, mut reads) = std::thread::scope(|s| {
        let (stop, running) = std::sync::mpsc::channel();
        let read = s.spawn(move || pinned_reads(reader, &running));
        let start = Instant::now();
        let mut head = 1;
        for part in edits.chunks_exact(batch / GROUPS) {
            head = w.commit(changes(part, &mut BTreeSet::new(), true))?;
        }
        assert_eq!(w.flush()?, head);
        let elapsed = start.elapsed();
        drop(stop);
        Ok::<_, Error>((head, elapsed, read.join().expect("pinned reader")?))
    })?;
    let stats = w.stats();
    assert_eq!(stats.generations, (n / batch) as u64);
    assert_eq!(stats.published, stats.generations * GROUPS as u64);
    drop(w);
    drop(lease);
    reads.sort_unstable();
    let growth = retained(path).zip(before).map(|(after, base)| after - base);
    verify(path, head, expected, true)?;
    println!(
        "{}",
        serde_json::json!({
            "kind":kind, "edits":n, "batch":batch, "order":order, "open_us":open_us,
            "retained_growth":growth, "elapsed_us":elapsed.as_micros(),
            "pinned_samples":reads.len(), "pinned_p95_us":reads[(reads.len()*95).div_ceil(100)-1],
            "pinned_max_us":reads.last(), "stats":stats
        })
    );
    Ok(())
}
