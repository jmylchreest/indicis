//! Native reference for the three example plans. Read Go's rankings on stdin.
use cap_std::fs::Dir;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, time::Instant};

type Rows = Vec<(String, f64)>;

fn merge(a: &Rows, b: &Rows, weights: Option<[f64; 2]>) -> Rows {
    let mut scores = BTreeMap::<String, f64>::new();
    for (i, list) in [a, b].iter().enumerate() {
        for (rank, (id, score)) in list.iter().enumerate() {
            let entry = scores.entry(id.clone()).or_default();
            if let Some(w) = weights {
                *entry = entry.max(w[i] * score);
            } else {
                *entry += 1.0 / (61 + rank) as f64;
            }
        }
    }
    let mut rows: Rows = scores.into_iter().collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    rows
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::args().nth(1).ok_or("expected site directory")?;
    let repeat: usize = std::env::args().nth(2).unwrap_or("1".into()).parse()?;
    let site = Dir::open_ambient_dir(root, cap_std::ambient_authority())?;
    let manifest: Value = serde_json::from_reader(site.open("manifest.json")?)?;
    for (name, source) in indicis_js::from_manifests(&[manifest])? {
        assert_eq!(site.read(name)?, source.as_bytes(), "{name}");
    }
    let go: BTreeMap<String, BTreeMap<String, Rows>> = serde_json::from_reader(io::stdin())?;
    let mut native = BTreeMap::new();
    for name in ["full", "title", "body"] {
        let reader =
            indicis::Reader::open_manifest(|path| site.open(path), &format!("{name}.json"))?;
        let mut queries = BTreeMap::new();
        let start = Instant::now();
        for _ in 0..repeat {
            for q in go[name].keys() {
                let rows: Rows = reader
                    .search(q, 0, true)?
                    .into_iter()
                    .map(|h| (h.id, h.score))
                    .collect();
                queries.insert(q, rows);
            }
        }
        eprintln!(
            "Rust {name} {:.1} us/query",
            start.elapsed().as_secs_f64() * 1e6 / (repeat * queries.len()) as f64
        );
        for (q, rows) in &queries {
            let expected = &go[name][*q];
            assert_eq!(rows.len(), expected.len());
            for ((a, x), (b, y)) in rows.iter().zip(expected) {
                assert!(a == b && (x - y).abs() < 1e-9, "{name} {q}");
            }
        }
        native.insert(name, queries);
    }
    let mut expected = json!({});
    for (q, full) in &native["full"] {
        let fields = merge(&native["title"][q], &native["body"][q], Some([4., 1.]));
        let combined = merge(full, &fields, None);
        expected[*q] = json!({"default":full,"fields":fields,"combined":combined});
    }
    println!("{expected}");
    Ok(())
}
