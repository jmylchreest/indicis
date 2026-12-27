//! Compare synchronous and deferred publication on repeated and scattered edits.
use indicis::{
    Changes, Record, Weights, commit_ranges, import_stream, journal_ranges, recover_ranges,
    verify_snapshot,
};
use std::time::Instant;
fn main() -> Result<(), indicis::Error> {
    for staged in ["sync", "prepared", "log"] {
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
                if staged == "log" {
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
            let report = verify_snapshot(path, 13, || false)?;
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
