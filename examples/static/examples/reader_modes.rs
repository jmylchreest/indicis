//! Paired static reader measurements for benches/publication.mjs.
#![allow(clippy::multiple_crate_versions)]
use cap_std::fs::Dir;
use indicis::{Match, Reader};
use serde_json::json;
use std::{io, time::Instant};

type Run<T> = Result<T, Box<dyn std::error::Error>>;

fn measure(
    start: Instant,
    query: impl Fn(&str) -> Result<Vec<Match>, indicis::Error>,
    requests: &[String],
) -> Run<()> {
    let open = start.elapsed().as_nanos();
    let mut times = Vec::new();
    let mut pages = Vec::new();
    for q in requests {
        let now = Instant::now();
        let hits = query(q)?;
        times.push(now.elapsed().as_nanos());
        pages.push(
            hits.into_iter()
                .map(|h| (h.id, h.score, h.card.title, h.card.url))
                .collect::<Vec<_>>(),
        );
    }
    println!("{}", json!({"open":open,"times":times,"pages":pages}));
    Ok(())
}

fn main() -> Run<()> {
    let mut args = std::env::args().skip(1);
    let root = args.next().ok_or("expected root")?;
    let mode = args.next().ok_or("expected mode")?;
    let samples: usize = args.next().ok_or("expected sample count")?.parse()?;
    let requests: Vec<String> = serde_json::from_reader(io::stdin().lock())?;
    let site = Dir::open_ambient_dir(root, cap_std::ambient_authority())?;
    for _ in 0..samples {
        let start = Instant::now();
        let reader = Reader::open(|path| site.open(path))?;
        match mode.as_str() {
            "lazy" => measure(start, |q| reader.query(q, 10, "default"), &requests)?,
            "eager" => {
                let loaded = reader.into_eager()?;
                measure(start, |q| loaded.query(q, 10, "default"), &requests)?;
            }
            _ => return Err("unknown open mode".into()),
        }
    }
    Ok(())
}
