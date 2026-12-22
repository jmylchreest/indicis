//! Fuse title and body rankings, then interleave an independent blog.
use indicis::composition::{Candidate, Collection, Fusion, Ranking, compose};

fn ranking(engine: &str, weight: f64, rows: &[(&str, f64)]) -> Ranking {
    Ranking {
        engine: engine.into(),
        weight,
        ranked: rows
            .iter()
            .map(|&(id, score)| Candidate {
                id: id.into(),
                score,
            })
            .collect(),
    }
}

fn main() -> Result<(), indicis::Error> {
    let docs = Collection {
        source: "docs".into(),
        fusion: Fusion::WeightedRrf,
        inputs: vec![
            ranking("title", 3., &[("install", 1.)]),
            ranking("body", 1., &[("setup", 90.), ("install", 20.)]),
        ],
    };
    let blog = Collection {
        source: "blog".into(),
        fusion: Fusion::Rrf,
        inputs: vec![ranking("text", 1., &[("install", 9.)])],
    };
    for hit in compose(&[docs, blog], 2)? {
        println!("{} {} {}", hit.source, hit.id, hit.contributions.len());
    }
    Ok(())
}
