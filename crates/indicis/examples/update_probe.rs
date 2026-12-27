//! Compare synchronous and deferred publication on repeated and scattered edits.
use indicis::{
    Changes, Record, Weights, commit_ranges, import_stream, journal_ranges, recover_ranges,
    verify_snapshot,
};
use std::time::Instant;
fn main() -> Result<(), indicis::Error> {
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
