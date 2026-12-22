//! Cross-language ranking and federation cases.
use indicis::composition::{Collection, Fusion, compose};
use serde::Deserialize;

#[derive(Deserialize)]
struct Fixture {
    collections: Vec<Collection>,
    expected: Vec<serde_json::Value>,
}

#[test]
fn portable_composition() -> Result<(), Box<dyn std::error::Error>> {
    let Fixture {
        mut collections,
        expected,
    } = serde_json::from_str(include_str!("composition.json"))?;
    for limit in [0, 2] {
        let hits = compose(&collections, limit)?;
        assert_eq!(hits.len(), if limit == 0 { expected.len() } else { limit });
        for (hit, want) in hits.iter().zip(&expected) {
            assert_eq!(hit.source, want["source"]);
            assert_eq!(hit.id, want["id"]);
            assert!((hit.score - want["score"].as_f64().ok_or("score")?).abs() < 1e-12);
            assert_eq!(hit.contributions.len(), 2);
        }
    }
    for (strategy, score) in [(Fusion::Max, 900.), (Fusion::Sum, 900.003)] {
        collections[0].fusion = strategy;
        let hits = compose(&collections, 1)?;
        assert_eq!(hits[0].id, "a");
        assert!((hits[0].score - score).abs() < 1e-10);
    }
    collections[0].inputs[0].ranked[1].id = "same".into();
    assert!(compose(&collections, 0).is_err());
    Ok(())
}
