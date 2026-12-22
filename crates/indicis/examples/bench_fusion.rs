//! Benchmark only composition of already ranked candidates.
use indicis::composition::{Collection, compose};
use serde::Deserialize;
use std::{hint::black_box, io, time::Instant};

#[derive(Deserialize)]
struct Case {
    collections: Vec<Collection>,
    limit: usize,
    samples: usize,
    warmup: usize,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let case: Case = serde_json::from_reader(io::stdin().lock())?;
    let run = || compose(&case.collections, case.limit);
    for _ in 0..case.warmup {
        black_box(run()?);
    }
    let mut times = Vec::with_capacity(case.samples);
    for _ in 0..case.samples {
        let start = Instant::now();
        let hits = black_box(run()?);
        times.push(start.elapsed().as_nanos());
        drop(hits);
    }
    serde_json::to_writer(
        io::stdout().lock(),
        &serde_json::json!({
            "hits": run()?, "ns": times
        }),
    )?;
    Ok(())
}
