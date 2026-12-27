//! Compare the cost of splitting one hot leaf with subsequent edit savings.
use indicis::{
    Changes, Record, Weights, commit_ranges_with_leaf_rows, import_stream, verify_snapshot,
};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::{fs, path::Path, time::Instant};
fn bytes(path: &Path) -> u64 {
    fs::read_dir(path)
        .expect("directory")
        .map(|file| file.expect("entry").metadata().expect("metadata").len())
        .sum()
}
fn text(n: u64, wide: bool) -> String {
    if !wide {
        return format!("original {n}");
    }
    let mut value = String::new();
    for i in 0..4 {
        for byte in Sha256::digest((n * 4 + i).to_le_bytes()) {
            write!(value, "{byte:02x}").expect("string");
        }
    }
    value
}
fn main() -> Result<(), indicis::Error> {
    let tmp = tempfile::tempdir().expect("scratch");
    for wide in [false, true] {
        println!("wide {wide}");
        for target in [4096, 256, 64] {
            let dir = tempfile::tempdir().expect("store");
            let path = dir.path();
            import_stream(
                path,
                Weights::default(),
                (0..32768).map(|n| Ok(Record::new("n", n.to_string(), text(n, wide)))),
                tmp.path(),
                || false,
            )?;
            let initial = bytes(path);
            let mut after = initial;
            let mut times = Vec::new();
            for n in 1..=21 {
                let edits = Changes {
                    records: vec![Record::new("n", "0", format!("revision {n}"))],
                    delete: vec![],
                };
                let start = Instant::now();
                commit_ranges_with_leaf_rows(path, n, edits, target, || false)?;
                let elapsed = start.elapsed();
                if n == 1 {
                    after = bytes(path);
                    println!(
                        "target {target} first {elapsed:?} added {}",
                        after - initial
                    );
                } else {
                    times.push(elapsed);
                }
            }
            times.sort_unstable();
            let report = verify_snapshot(path, 22, || false)?;
            println!(
                "target {target} next 20 added {} median {:?} p95 {:?} live {}",
                bytes(path) - after,
                (times[9] + times[10]) / 2,
                times[18],
                report.verified_bytes
            );
        }
    }
    Ok(())
}
