//! Compare synchronous and deferred publication on repeated and scattered edits.
use indicis::{
    Changes, Record, Weights, commit_ranges, import_stream, journal_ranges, recover_ranges,
    verify_snapshot,
};
use std::time::Instant;
#[path = "update_probe/mixed.rs"]
mod mixed;
fn main() -> Result<(), indicis::Error> {
    if std::env::args().nth(1).as_deref() == Some("sustained") {
        return sustained(false, false);
    }
    match std::env::args().nth(1).as_deref() {
        Some("mixed") => return mixed::run(false),
        Some("paced") => return mixed::run(true),
        Some("sustained-wait") => return sustained(true, false),
        Some(
            "construction" | "workers" | "packing" | "inline" | "inline-large" | "adaptive"
            | "adaptive-large",
        ) => {
            return sustained(true, true);
        }
        Some("packing-reads" | "compact") => return packing_reads(),
        Some("pairs") => return pairs(None, 4096),
        Some("verify") => return pairs(Some(indicis::GroupPolicy::Journalled), 4096),
        Some("verify-pipeline") => return pairs(Some(indicis::GroupPolicy::Pipelined), 4096),
        Some("verify-split") => return pairs(Some(indicis::GroupPolicy::Journalled), 256),
        Some("verify-split-pipeline") => return pairs(Some(indicis::GroupPolicy::Pipelined), 256),
        _ => (),
    }
    if std::env::args().nth(1).as_deref() == Some("groups") {
        return groups();
    }
    if std::env::args().nth(1).as_deref() == Some("intervals") {
        return checkpoint_intervals();
    }
    compare_updates()
}
fn compare_updates() -> Result<(), indicis::Error> {
    for staged in [
        "sync",
        "prepared",
        "log",
        "group",
        "group_changed",
        "group_wal",
    ] {
        for hot in [false, true] {
            let dir = tempfile::tempdir().expect("store");
            let tmp = tempfile::tempdir().expect("scratch");
            let path = dir.path();
            import_stream(
                path,
                Weights::default(),
                (0..16384).map(|i| Ok(Record::new("n", i.to_string(), "original"))),
                tmp.path(),
                || false,
            )?;
            let mut times = Vec::new();
            let mut ack = Vec::new();
            let group_start = Instant::now();
            for n in 1..=12 {
                let changes = Changes {
                    records: (0..8)
                        .map(|i| {
                            Record::new(
                                "n",
                                if hot { i } else { (n * 797 + i * 211) % 16384 }.to_string(),
                                format!("revision {n}"),
                            )
                        })
                        .collect(),
                    delete: vec![],
                };
                let t = Instant::now();
                if staged.starts_with("group") {
                    if staged == "group_wal" {
                        let receipt = indicis::append_ranges(
                            path,
                            1,
                            &changes,
                            indicis::WalBudget {
                                bytes: 1 << 20,
                                batches: 12,
                            },
                            || false,
                        )?;
                        assert_eq!(receipt.generation, 2);
                    } else {
                        assert_eq!(indicis::extend_ranges(path, 1, &changes, || false)?, 2);
                    }
                    ack.push(t.elapsed());
                    if n == 12 {
                        let replay = Instant::now();
                        let generation = if staged == "group_changed" {
                            indicis::recover_changed_ranges(path, || false)?
                        } else {
                            recover_ranges(path, || false)?
                        };
                        assert_eq!(generation, 2);
                        println!(
                            "{staged} hot {hot} twelve batches {:?} replay {:?}",
                            group_start.elapsed(),
                            replay.elapsed()
                        );
                    }
                } else if staged == "log" {
                    indicis::log_ranges(path, n, &changes, || false)?;
                    ack.push(t.elapsed());
                    assert_eq!(recover_ranges(path, || false)?, n + 1);
                } else if staged == "prepared" {
                    journal_ranges(path, n, changes, || false)?;
                    assert_eq!(recover_ranges(path, || false)?, n + 1);
                } else {
                    commit_ranges(path, n, changes, || false)?;
                }
                times.push(t.elapsed());
            }
            times.sort_unstable();
            if !ack.is_empty() {
                ack.sort_unstable();
                println!("log acknowledgement {:?}", (ack[5] + ack[6]) / 2);
            }
            let report = verify_snapshot(
                path,
                if staged.starts_with("group") { 2 } else { 13 },
                || false,
            )?;
            println!(
                "staged {staged} hot {hot} median {:?} max {:?} bytes {}",
                (times[5] + times[6]) / 2,
                times[11],
                report.verified_bytes
            );
        }
    }
    Ok(())
}

fn checkpoint_intervals() -> Result<(), indicis::Error> {
    for segmented in [false, true] {
        let dir = tempfile::tempdir().expect("store");
        let tmp = tempfile::tempdir().expect("scratch");
        let path = dir.path();
        let mut head = import_stream(
            path,
            Weights::default(),
            [Ok(Record::new("n", "seed", "seed"))],
            tmp.path(),
            || false,
        )?;
        let mut times = Vec::new();
        let mut publication = std::time::Duration::ZERO;
        let start = Instant::now();
        for index in 0..128 {
            let changes = Changes {
                records: (0..16)
                    .map(|row| Record::new("n", format!("{index}-{row}"), "sample".repeat(128)))
                    .collect(),
                delete: vec![],
            };
            let t = Instant::now();
            if segmented {
                let receipt = indicis::append_ranges(
                    path,
                    head,
                    &changes,
                    indicis::WalBudget {
                        batches: 64,
                        bytes: 2 << 20,
                    },
                    || false,
                )?;
                assert_eq!(receipt.batches, index % 64 + 1);
            } else {
                indicis::extend_ranges(path, head, &changes, || false)?;
            }
            times.push(t.elapsed());
            if index % 64 == 63 {
                let t = Instant::now();
                head = recover_ranges(path, || false)?;
                publication += t.elapsed();
            }
        }
        let total = start.elapsed();
        times.sort_unstable();
        assert_eq!(head, 3);
        let report = verify_snapshot(path, head, || false)?;
        println!(
            "segmented {segmented} 128 batches p50 {:?} p95 {:?} checkpoints {publication:?} total {total:?} verified {}",
            times[63], times[121], report.verified_bytes
        );
    }
    Ok(())
}

fn groups() -> Result<(), indicis::Error> {
    use indicis::{GroupOptions, GroupPolicy, GroupWriter};
    for hot in [false, true] {
        for policy in [
            None,
            Some(GroupPolicy::Published),
            Some(GroupPolicy::Journalled),
            Some(GroupPolicy::Pipelined),
        ] {
            let dir = tempfile::tempdir().expect("store");
            let tmp = tempfile::tempdir().expect("scratch");
            let path = dir.path();
            import_stream(
                path,
                Weights::default(),
                (0..16384).map(|i| Ok(Record::new("n", i.to_string(), "original"))),
                tmp.path(),
                || false,
            )?;
            let writer = policy
                .map(|policy| {
                    GroupWriter::open(
                        path,
                        1,
                        GroupOptions {
                            requests: 8,
                            bytes: 1 << 20,
                            delay: std::time::Duration::from_millis(2),
                            policy,
                        },
                    )
                })
                .transpose()?;
            let mut head = 1;
            let mut times = Vec::new();
            let start = Instant::now();
            for wave in 0..8 {
                let burst = Instant::now();
                let mut tickets = Vec::new();
                for i in 0..8 {
                    let n = wave * 8 + i;
                    let changes = Changes {
                        records: vec![Record::new(
                            "n",
                            if hot { 0 } else { n * 797 % 16384 }.to_string(),
                            format!("revision {n}"),
                        )],
                        delete: vec![],
                    };
                    if let Some(w) = &writer {
                        tickets.push(w.submit(changes)?);
                    } else {
                        head = commit_ranges(path, head, changes, || false)?;
                        times.push(burst.elapsed());
                    }
                }
                for ticket in tickets {
                    head = ticket.wait()?;
                    times.push(burst.elapsed());
                }
            }
            let last = start.elapsed();
            if let Some(w) = &writer {
                assert_eq!(w.flush()?, head);
            }
            let total = start.elapsed();
            drop(writer);
            verify_group(path, head, hot)?;
            times.sort_unstable();
            println!(
                "{policy:?} hot {hot} groups {} burst-to-ack p50 {:?} p95 {:?} max {:?} last ack {last:?} visible {total:?}",
                head - 1,
                times[31],
                times[60],
                times[63]
            );
        }
    }
    Ok(())
}

fn verify_group(path: &std::path::Path, head: u64, hot: bool) -> Result<(), indicis::Error> {
    verify_snapshot(path, head, || false)?;
    let mut db =
        indicis::Database::open(indicis::FileStore::open(path)?, indicis::Options::default())?;
    let mut expected = std::collections::BTreeMap::new();
    for n in 0..64 {
        expected.insert(
            if hot { 0 } else { n * 797 % 16384 }.to_string(),
            format!("revision {n}"),
        );
    }
    assert_eq!(
        db.walk_records(
            head,
            || false,
            |row| {
                assert_eq!(
                    row.text,
                    expected.remove(&row.id).as_deref().unwrap_or("original")
                );
                Ok(())
            }
        )?,
        16384
    );
    assert!(expected.is_empty());
    Ok(())
}

// Alternate order on one store. Draining each pair isolates the latency of a
// follower from the steady-state throughput limit of full verification.
fn pairs(compare: Option<indicis::GroupPolicy>, leaf_rows: usize) -> Result<(), indicis::Error> {
    use indicis::{
        GroupOptions,
        GroupPolicy::{Journalled, Pipelined},
        GroupWriter,
    };
    let dir = tempfile::tempdir().expect("store");
    let scratch = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    indicis::import_stream_with_leaf_rows(
        path,
        Weights::default(),
        (0..131_072).map(|i| Ok(Record::new("n", i.to_string(), "original"))),
        scratch.path(),
        leaf_rows,
        || false,
    )?;
    let mut head = 1;
    let mut expected = std::collections::BTreeMap::new();
    let mut samples = [Vec::new(), Vec::new()];
    let mut opens = [Vec::new(), Vec::new()];
    let modes = compare.map_or([(Journalled, false), (Pipelined, false)], |p| {
        [(p, false), (p, true)]
    });
    for index in [0, 1, 1, 0].into_iter().cycle().take(8) {
        let (policy, incremental) = modes[index];
        let options = GroupOptions {
            requests: 1,
            bytes: 1 << 20,
            delay: std::time::Duration::ZERO,
            policy,
        };
        let opening = Instant::now();
        let w = if incremental {
            GroupWriter::open_incremental(path, head, options)?
        } else {
            GroupWriter::open(path, head, options)?
        };
        opens[index].push(opening.elapsed());
        for _ in 0..8 {
            let mut edit = |n: u64| {
                let id = (n * 797 % 131_072).to_string();
                let text = format!("revision {n}");
                expected.insert(id.clone(), text.clone());
                Changes {
                    records: vec![Record::new("n", id, text)],
                    delete: vec![],
                }
            };
            let first = edit(head + 1);
            let second = edit(head + 2);
            let start = Instant::now();
            assert_eq!(w.commit(first)?, head + 1);
            let follower = Instant::now();
            head += 2;
            assert_eq!(w.commit(second)?, head);
            let latency = follower.elapsed();
            let both = start.elapsed();
            assert_eq!(w.flush()?, head);
            samples[index].push([latency, both, start.elapsed()]);
        }
    }
    let report = verify_snapshot(path, head, || false)?;
    println!(
        "objects {} verified bytes {}",
        report.verified_objects, report.verified_bytes
    );
    let mut db =
        indicis::Database::open(indicis::FileStore::open(path)?, indicis::Options::default())?;
    assert_eq!(
        db.walk_records(
            head,
            || false,
            |row| {
                assert_eq!(
                    row.text,
                    expected.remove(&row.id).as_deref().unwrap_or("original")
                );
                Ok(())
            }
        )?,
        131_072
    );
    assert!(expected.is_empty());
    for (index, rows) in samples.into_iter().enumerate() {
        let (policy, incremental) = modes[index];
        println!(
            "{policy:?} incremental {incremental} opens {:?}",
            opens[index]
        );
        for (i, label) in ["follower", "both", "published"].iter().enumerate() {
            let mut times: Vec<_> = rows.iter().map(|row| row[i]).collect();
            times.sort_unstable();
            println!(
                "{policy:?} {label} p50 {:?} p95 {:?} max {:?}",
                times[15], times[30], times[31]
            );
        }
    }
    Ok(())
}

fn sustained(wait: bool, construction: bool) -> Result<(), indicis::Error> {
    use indicis::GroupPolicy::{Checkpointed, Journalled, Pipelined};
    let batched = |batches| Checkpointed {
        batches,
        bytes: 8 << 20,
        interval: std::time::Duration::from_secs(1),
    };
    let dir = tempfile::tempdir().expect("store");
    let scratch = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    indicis::import_stream_with_leaf_rows(
        path,
        Weights::default(),
        (0..131_072).map(|i| Ok(Record::new("n", i.to_string(), "original"))),
        scratch.path(),
        512,
        || false,
    )?;
    let mut head = 1;
    let mut expected = std::collections::BTreeMap::new();
    let mut revision = 0;
    let mode = std::env::args().nth(1);
    let large = matches!(mode.as_deref(), Some("inline-large" | "adaptive-large"));
    let adaptive = matches!(mode.as_deref(), Some("adaptive" | "adaptive-large"));
    let inline = large || adaptive || mode.as_deref() == Some("inline");
    let packing = inline || std::env::args().nth(1).as_deref() == Some("packing");
    let workers = packing || std::env::args().nth(1).as_deref() == Some("workers");
    for hot in [false, true] {
        let modes = if construction {
            [
                indicis::GroupPolicy::Published,
                Journalled,
                Pipelined,
                batched(4),
                indicis::GroupPolicy::AsyncCheckpointed {
                    batches: 4,
                    bytes: 8 << 20,
                    interval: std::time::Duration::from_secs(1),
                },
            ]
        } else {
            [Journalled, Pipelined, batched(2), batched(4), batched(8)]
        };
        for (index, policy) in modes.into_iter().chain(modes.into_iter().rev()).enumerate() {
            if workers && index >= 8 {
                break;
            }
            let alternate = workers && matches!(index, 1 | 2 | 4 | 7);
            let layout = indicis::CheckpointLayout {
                parallel: alternate && !packing,
                packed: inline || alternate && packing,
            };
            let policy = if workers {
                batched(if large { 16 } else { 4 })
            } else {
                policy
            };
            let mut edits = Vec::new();
            for i in 0..128 {
                revision += 1;
                let id = if hot { i % 8 } else { i * 797 % 131_072 }.to_string();
                let mut text = format!("revision {revision}");
                if large {
                    text.push_str(&"x".repeat(4096));
                }
                expected.insert(id.clone(), text.clone());
                edits.push(Record::new("n", id, text));
            }
            let log = if !inline || !alternate {
                LogMode::Segmented
            } else if adaptive {
                LogMode::Adaptive
            } else {
                LogMode::Inline
            };
            head = stream_writes(path, head, policy, hot, &edits, wait, (layout, log))?;
            verify_snapshot(path, head, || false)?;
            let mut db = indicis::Database::open(
                indicis::FileStore::open(path)?,
                indicis::Options::default(),
            )?;
            let mut remaining = expected.clone();
            assert_eq!(
                db.walk_records(
                    head,
                    || false,
                    |row| {
                        assert_eq!(
                            row.text,
                            remaining.remove(&row.id).as_deref().unwrap_or("original")
                        );
                        Ok(())
                    }
                )?,
                131_072
            );
            assert!(remaining.is_empty());
        }
    }
    Ok(())
}

enum LogMode {
    Segmented,
    Inline,
    Adaptive,
}

fn stream_writes(
    path: &std::path::Path,
    head: u64,
    policy: indicis::GroupPolicy,
    hot: bool,
    edits: &[Record],
    wait: bool,
    (layout, log): (indicis::CheckpointLayout, LogMode),
) -> Result<u64, indicis::Error> {
    use indicis::{Error, GroupOptions, GroupTicket, GroupWriter};
    let options = GroupOptions {
        requests: 4,
        bytes: 1 << 20,
        delay: std::time::Duration::from_millis(1),
        policy,
    };
    let writer = if matches!(log, LogMode::Adaptive) {
        print!("adaptive ");
        GroupWriter::open_adaptive(path, head, options, false, layout)?
    } else if matches!(log, LogMode::Inline) {
        print!("inline ");
        GroupWriter::open_inline(path, head, options, false, layout)?
    } else if layout.parallel || layout.packed {
        print!(
            "{} ",
            if layout.parallel {
                "parallel"
            } else {
                "packed"
            }
        );
        GroupWriter::open_with_layout(path, head, options, false, layout)?
    } else {
        GroupWriter::open(path, head, options)?
    };
    if wait {
        let next = waiting_writes(&writer, head, policy, hot, edits)?;
        let stats = writer.stats();
        assert_eq!(stats.accepted, stats.published);
        assert_eq!(stats.generations, next - head);
        println!("{}", serde_json::to_string(&stats).expect("stats"));
        return Ok(next);
    }
    let mut pending = std::collections::VecDeque::<(Instant, GroupTicket)>::new();
    let mut submitted = 0;
    let mut rejected = 0;
    let mut times = Vec::new();
    let mut last = head;
    let start = Instant::now();
    while times.len() < edits.len() {
        while submitted < edits.len() && pending.len() < 16 {
            let now = Instant::now();
            match writer.submit(Changes {
                records: vec![edits[submitted].clone()],
                delete: vec![],
            }) {
                Ok(ticket) => {
                    submitted += 1;
                    pending.push_back((now, ticket));
                }
                Err(Error::Limit) if !pending.is_empty() => {
                    rejected += 1;
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        let (at, ticket) = pending.pop_front().expect("accepted");
        let n = ticket.wait()?;
        assert!(n == last || n == last + 1);
        last = n;
        times.push(at.elapsed());
    }
    let ack = start.elapsed();
    assert_eq!(writer.flush()?, last);
    let total = start.elapsed();
    times.sort_unstable();
    println!(
        "{policy:?} hot {hot} generations {} retries {rejected} p50 {:?} p95 {:?} max {:?} ack {ack:?} published {total:?}",
        last - head,
        times[63],
        times[121],
        times[127]
    );
    Ok(last)
}

fn waiting_writes(
    writer: &indicis::GroupWriter,
    head: u64,
    policy: indicis::GroupPolicy,
    hot: bool,
    edits: &[Record],
) -> Result<u64, indicis::Error> {
    let start = Instant::now();
    let (last, mut times, mut admission) = observe(writer, head, edits)?;
    let ack = start.elapsed();
    assert_eq!(writer.flush()?, last);
    let total = start.elapsed();
    times.sort_unstable();
    admission.sort_unstable();
    println!(
        "{policy:?} hot {hot} generations {} admission95 {:?} p50 {:?} p95 {:?} max {:?} ack {ack:?} published {total:?}",
        last - head,
        admission[121],
        times[63],
        times[121],
        times[127]
    );
    Ok(last)
}

type Timings = (u64, Vec<std::time::Duration>, Vec<std::time::Duration>);
fn observe(
    writer: &indicis::GroupWriter,
    head: u64,
    edits: &[Record],
) -> Result<Timings, indicis::Error> {
    let (send, receive) = std::sync::mpsc::sync_channel::<(Instant, indicis::GroupTicket)>(16);
    let reader = std::thread::spawn(move || {
        let mut last = head;
        let mut times = Vec::new();
        for (at, ticket) in receive {
            let n = ticket.wait()?;
            assert!(n == last || n == last + 1);
            last = n;
            times.push(at.elapsed());
        }
        Ok::<_, indicis::Error>((last, times))
    });
    let mut admission = Vec::new();

    for row in edits {
        let now = Instant::now();
        let ticket = writer.submit_wait(
            Changes {
                records: vec![row.clone()],
                delete: vec![],
            },
            std::time::Duration::from_secs(60),
        )?;
        admission.push(now.elapsed());
        if send.send((now, ticket)).is_err() {
            break;
        }
    }
    drop(send);
    let (last, times) = reader.join().expect("observer")?;
    assert_eq!(times.len(), edits.len());
    Ok((last, times, admission))
}

#[cfg(unix)]
fn footprint(path: &std::path::Path) {
    use std::os::unix::fs::MetadataExt;
    let mut inodes = std::collections::BTreeSet::new();
    let mut bytes = 0;
    let mut allocated = 0;
    for item in std::fs::read_dir(path).expect("store") {
        let m = item.expect("entry").metadata().expect("metadata");
        if m.is_file() && inodes.insert((m.dev(), m.ino())) {
            bytes += m.len();
            allocated += m.blocks() * 512;
        }
    }
    println!("files {} bytes {bytes} allocated {allocated}", inodes.len());
}

fn packing_reads() -> Result<(), indicis::Error> {
    use indicis::{
        CheckpointLayout, CollectionReader, FileStore, GroupPolicy, Key, OpenOptions, Residency,
    };
    let dir = tempfile::tempdir().expect("store");
    let loose = tempfile::tempdir().expect("export");
    let scratch = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    indicis::import_stream_with_leaf_rows(
        path,
        Weights::default(),
        (0..32768).map(|i| Ok(Record::new("n", i.to_string(), "original"))),
        scratch.path(),
        256,
        || false,
    )?;
    let edits: Vec<_> = (0..128)
        .map(|i| Record::new("n", (i * 797 % 32768).to_string(), "new"))
        .collect();
    let head = stream_writes(
        path,
        1,
        GroupPolicy::Checkpointed {
            batches: 4,
            bytes: 8 << 20,
            interval: std::time::Duration::from_secs(1),
        },
        false,
        &edits,
        true,
        (
            CheckpointLayout {
                packed: true,
                parallel: false,
            },
            LogMode::Segmented,
        ),
    )?;
    let mut db = indicis::Database::open(FileStore::open(path)?, indicis::Options::default())?;
    db.collect(head, 1, true)?;
    drop(db);
    let digest = indicis::export_snapshot(path, loose.path(), head, || false)?.root_digest;
    if std::env::args().nth(1).as_deref() == Some("compact") {
        measure_compaction(path, head)?;
    }
    let keys: Vec<_> = edits
        .into_iter()
        .map(|row| Key {
            namespace: row.namespace.clone(),
            id: row.id.clone(),
        })
        .collect();
    for source in [path, loose.path()] {
        assert_eq!(verify_snapshot(source, head, || false)?.root_digest, digest);
        println!("packed {}", source == path);
        #[cfg(unix)]
        footprint(source);
    }
    for residency in [Residency::Lazy, Residency::Budgeted] {
        for source in [path, loose.path(), loose.path(), path] {
            let mut reader = CollectionReader::open_snapshot(
                FileStore::open_readonly(source)?,
                head,
                OpenOptions {
                    residency,
                    budget: 8 << 20,
                    ..OpenOptions::default()
                },
                |_, _| true,
            )?;
            for _ in 0..5 {
                let start = Instant::now();
                for key in &keys {
                    assert!(reader.lookup_until(key, &[], || false)?.is_some());
                }
                let single = start.elapsed();
                let start = Instant::now();
                assert!(
                    reader
                        .lookup_many_until(&keys, &[], || false)?
                        .iter()
                        .all(Option::is_some)
                );
                println!(
                    "{residency:?} {} {} {}",
                    source == path,
                    single.as_micros(),
                    start.elapsed().as_micros()
                );
            }
        }
    }
    Ok(())
}

fn measure_compaction(path: &std::path::Path, head: u64) -> Result<(), indicis::Error> {
    use indicis::{FileStore, Storage, compact_packs};
    let store = FileStore::open_readonly(path)?;
    let _lease = store.acquire_lease(head)?;
    let names = store.list()?;
    #[cfg(unix)]
    footprint(path);
    let start = Instant::now();
    let report = compact_packs(path, &names, false, || false)?;
    let preview = start.elapsed();
    let start = Instant::now();
    assert_eq!(compact_packs(path, &names, true, || false)?, report);
    let applied = start.elapsed();
    assert_eq!(compact_packs(path, &names, false, || false)?.packs, 0);
    println!("{report:?} preview {preview:?} apply {applied:?}");
    Ok(())
}
