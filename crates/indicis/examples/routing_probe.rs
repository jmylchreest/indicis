//! Measure root routing only. No document payloads or disk reads.
use indicis::RangeHeat;
use std::{fmt::Write, time::Instant};
fn main() {
    let mut heat = RangeHeat::default();
    let mut id = String::new();
    let start = Instant::now();
    for n in 1..=100_000_000 {
        id.clear();
        write!(id, "{n}").expect("id");
        heat.record("events", &id, 1);
        if matches!(n, 10_000_000 | 100_000_000) {
            let scores = heat.scores();
            println!(
                "{n} keys in {:?}, min {:?}, max {:?}",
                start.elapsed(),
                scores.iter().min(),
                scores.iter().max()
            );
        }
    }
    let hot = heat.record("events", "hot", 900_000_000);
    println!("900M extra requests for one key land on slot {hot}");
}
