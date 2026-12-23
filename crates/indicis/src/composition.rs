//! Compose already authorised engine rankings without comparing scores across collections.
use crate::Error;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

/// Versioned scoring rules for a single collection.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[non_exhaustive]
pub enum Fusion {
    /// Reciprocal rank with a fixed offset of 60 and unit weights.
    #[serde(rename = "rrf-v1")]
    Rrf,
    /// Reciprocal rank with an explicit weight per engine.
    #[serde(rename = "weighted-rrf-v1")]
    WeightedRrf,
    /// Sum weighted scores on a comparable scale.
    #[serde(rename = "sum-v1")]
    Sum,
    /// Keep the largest weighted score among engines containing a document.
    #[serde(rename = "max-v1")]
    Max,
}

/// One authorised candidate. The position in the input defines its rank.
#[derive(Debug, Deserialize, Serialize)]
pub struct Candidate {
    /// Collection-local document identity.
    pub id: String,
    /// Finite engine score.
    pub score: f64,
}

/// An ordered result list from one engine instance.
#[derive(Debug, Deserialize, Serialize)]
pub struct Ranking {
    /// Unique instance name in this collection.
    pub engine: String,
    /// Positive multiplier, at most 100.
    pub weight: f64,
    /// Best candidate first. Each identity occurs at most once.
    pub ranked: Vec<Candidate>,
}

/// All inputs share an authorised collection snapshot and document identities.
#[derive(Debug, Deserialize, Serialize)]
pub struct Collection {
    /// Unique name used to distinguish independent collections.
    pub source: String,
    /// Rule for combining this collection's rankings.
    pub fusion: Fusion,
    /// Ordered engine lists.
    pub inputs: Vec<Ranking>,
}

/// Per-engine evidence for a fused hit.
#[derive(Debug, Serialize)]
pub struct Contribution {
    /// Engine instance name.
    pub engine: String,
    /// One-based input position.
    pub rank: u32,
    /// Weighted value before summation or maximum selection.
    pub value: f64,
}

/// A document and its collection-local score.
#[derive(Debug, Serialize)]
pub struct ComposedHit {
    /// Collection name.
    pub source: String,
    /// Stable identity within the collection.
    pub id: String,
    /// Score after fusion, meaningful only within the collection.
    pub score: f64,
    /// Evidence in input order, omitting absent engines.
    pub contributions: Vec<Contribution>,
}

impl Fusion {
    fn value(self, rank: u32, score: f64, weight: f64) -> f64 {
        match self {
            Self::Rrf | Self::WeightedRrf => weight / (60.0 + f64::from(rank)),
            Self::Sum | Self::Max => weight * score,
        }
    }
}

fn fuse(collection: &Collection) -> Result<Vec<ComposedHit>, Error> {
    accumulate(
        collection,
        |id, score, contributions| ComposedHit {
            source: collection.source.clone(),
            id,
            score,
            contributions,
        },
        true,
    )
}

pub(crate) fn candidates(collection: &Collection) -> Result<Vec<Candidate>, Error> {
    accumulate(collection, |id, score, _| Candidate { id, score }, false)
}

fn accumulate<T>(
    collection: &Collection,
    finish: impl Fn(String, f64, Vec<Contribution>) -> T,
    explain: bool,
) -> Result<Vec<T>, Error> {
    let mut engines = BTreeSet::new();
    let mut hits = HashMap::new();
    if !(1..=16).contains(&collection.inputs.len()) {
        return Err(Error::Invalid);
    }
    for (index, input) in collection.inputs.iter().enumerate() {
        let weight = input.weight;
        if input.engine.len() > 128
            || input.engine.trim().is_empty()
            || !engines.insert(&input.engine)
            || !(weight > 0. && weight <= 100.)
            || (matches!(collection.fusion, Fusion::Rrf) && weight.to_bits() != 1.0_f64.to_bits())
        {
            return Err(Error::Invalid);
        }

        for (i, candidate) in input.ranked.iter().enumerate() {
            if candidate.id.is_empty() || !candidate.score.is_finite() {
                return Err(Error::Invalid);
            }
            let rank = u32::try_from(i + 1).map_err(|_| Error::Invalid)?;
            let value = collection.fusion.value(rank, candidate.score, weight);
            let (score, previous, contributions) =
                hits.entry(candidate.id.as_str())
                    .or_insert((value, None, Vec::new()));
            if *previous == Some(index) {
                return Err(Error::Invalid);
            }
            if previous.replace(index).is_some() {
                *score = match collection.fusion {
                    Fusion::Max => score.max(value),
                    _ => *score + value,
                };
            }
            if !value.is_finite() || !score.is_finite() {
                return Err(Error::Invalid);
            }
            if explain {
                contributions.push(Contribution {
                    engine: input.engine.clone(),
                    rank,
                    value,
                });
            }
        }
    }
    let mut ranked: Vec<_> = hits.into_iter().collect();
    ranked.sort_unstable_by(|(id_a, (a, _, _)), (id_b, (b, _, _))| {
        b.partial_cmp(a)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| id_a.cmp(id_b))
    });
    Ok(ranked
        .into_iter()
        .map(|(id, (score, _, parts))| finish(id.to_owned(), score, parts))
        .collect())
}

/// Fuse each collection separately, then interleave by ordinal position and source order.
/// Pass zero for unlimited results. Authorise and deduplicate each input before calling.
/// # Errors
/// Rejects missing or duplicate names, repeated IDs, invalid weights and non-finite scores.
pub fn compose(collections: &[Collection], limit: usize) -> Result<Vec<ComposedHit>, Error> {
    let mut names = BTreeSet::new();
    let mut lists = std::collections::VecDeque::new();
    for collection in collections {
        if collection.source.len() > 128
            || collection.source.trim().is_empty()
            || !names.insert(&collection.source)
        {
            return Err(Error::Invalid);
        }
        lists.push_back(fuse(collection)?.into_iter());
    }
    let mut out = Vec::new();
    while let Some(mut list) = lists.pop_front() {
        if let Some(hit) = list.next() {
            out.push(hit);
            if out.len() == limit {
                break;
            }
            lists.push_back(list);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_fusion_preserves_scores_and_ties() -> Result<(), Error> {
        for fusion in [Fusion::Rrf, Fusion::WeightedRrf, Fusion::Sum, Fusion::Max] {
            let mut collection = Collection {
                source: "docs".into(),
                fusion,
                inputs: [("a", ["z", "a"]), ("b", ["a", "z"])]
                    .into_iter()
                    .map(|(name, ids)| Ranking {
                        engine: name.into(),
                        weight: 1.,
                        ranked: ids
                            .map(|id| Candidate {
                                id: id.into(),
                                score: 1.,
                            })
                            .into(),
                    })
                    .collect(),
            };
            let rows = candidates(&collection)?;
            assert_eq!(rows[0].id, "a");
            assert_eq!(rows[1].id, "z");
            for (row, hit) in rows.iter().zip(fuse(&collection)?) {
                assert_eq!(row.id, hit.id);
                assert_eq!(row.score.to_bits(), hit.score.to_bits());
                assert_eq!(hit.contributions.len(), 2);
            }
            collection.inputs[1].ranked.push(Candidate {
                id: "a".into(),
                score: 1.,
            });
            assert!(matches!(candidates(&collection), Err(Error::Invalid)));
        }
        Ok(())
    }
}
