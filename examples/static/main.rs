//! Native reference for the published plans. Read queries on stdin.
#![allow(clippy::multiple_crate_versions)] // cap-std platform compatibility dependencies.
use cap_std::fs::Dir;
use serde_json::Value;
use std::{collections::BTreeMap, io, time::Instant};

type Rows = Vec<(String, f64)>;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::args().nth(1).ok_or("expected site directory")?;
    let repeat: u32 = std::env::args().nth(2).as_deref().unwrap_or("1").parse()?;
    let site = Dir::open_ambient_dir(root, cap_std::ambient_authority())?;
    let manifest: Value = serde_json::from_reader(site.open("manifest.json")?)?;
    for (name, source) in indicis_js::from_manifests(std::slice::from_ref(&manifest))? {
        assert_eq!(site.read(name)?, source.as_bytes(), "{name}");
    }
    let requests: Vec<String> = serde_json::from_reader(io::stdin())?;
    let count = f64::from(repeat) * f64::from(u32::try_from(requests.len())?);
    if count == 0.0 {
        return Err("expected queries and a positive repeat count".into());
    }
    let reader = indicis::Reader::open(|path| site.open(path))?;
    let mut results = BTreeMap::new();
    for name in manifest["plans"].as_object().ok_or("missing plans")?.keys() {
        let start = Instant::now();
        for _ in 0..repeat {
            for q in &requests {
                let rows: Rows = reader
                    .query(q, 0, name)?
                    .into_iter()
                    .map(|h| (h.id, h.score))
                    .collect();
                results
                    .entry(q)
                    .or_insert_with(BTreeMap::new)
                    .insert(name, rows);
            }
        }
        eprintln!(
            "Rust {name} {:.1} us/query",
            start.elapsed().as_secs_f64() * 1e6 / count
        );
    }
    serde_json::to_writer(io::stdout().lock(), &results)?;
    Ok(())
}
