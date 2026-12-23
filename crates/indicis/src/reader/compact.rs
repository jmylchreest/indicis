//! Compact v3 keeps stable posting IDs. Only the two metadata columns use ordinals.
use super::{Error, Manifest, Map, Params, Shard, safe};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::sync::Arc;

pub(super) enum Column<T> {
    Inline(Arc<Vec<T>>),
    External(String),
}

impl<T: DeserializeOwned> Column<T> {
    fn parse(value: Value, count: usize, valid: impl Fn(&T) -> bool) -> Result<Self, Error> {
        if let Value::String(path) = value {
            if !safe(&path) || !path.starts_with("metadata/") || !path.ends_with(".json.gz") {
                return Err(Error::Invalid);
            }
            return Ok(Self::External(path));
        }
        let rows: Vec<T> = serde_json::from_value(value).map_err(|_| Error::Invalid)?;
        if rows.len() != count || !rows.iter().all(valid) {
            return Err(Error::Invalid);
        }
        Ok(Self::Inline(Arc::new(rows)))
    }
    pub fn resolve(
        &self,
        count: usize,
        valid: impl Fn(&T) -> bool,
        load: impl FnOnce(&str) -> Result<Arc<Vec<T>>, Error>,
    ) -> Result<Arc<Vec<T>>, Error> {
        match self {
            Self::Inline(rows) => Ok(Arc::clone(rows)),
            Self::External(path) => {
                let rows = load(path)?;
                if rows.len() != count || !rows.iter().all(valid) {
                    return Err(Error::Invalid);
                }
                Ok(rows)
            }
        }
    }
}

#[derive(Deserialize)]
struct Projection {
    lengths: Value,
    avgdl: f64,
    shards: Vec<Shard>,
    trigrams: Vec<Shard>,
}

pub(super) struct Layout {
    pub ordinals: Map<String, usize>,
    pub fragments: Column<String>,
    pub lengths: Vec<Column<u32>>,
    pub scoring: Vec<Params>,
}

impl Layout {
    pub fn parse(
        data: &mut Value,
        profile: &str,
        indexes: &mut Vec<Manifest>,
    ) -> Result<Self, Error> {
        let ids: Vec<String> =
            serde_json::from_value(data["documents"].take()).map_err(|_| Error::Invalid)?;
        if ids.iter().any(String::is_empty) || ids.windows(2).any(|w| w[0] >= w[1]) {
            return Err(Error::Invalid);
        }
        let count = u32::try_from(ids.len()).map_err(|_| Error::Limit)?;
        let fragments = Column::parse(data["fragments"].take(), ids.len(), |s: &String| safe(s))?;
        let specs = data["projections"]
            .as_array_mut()
            .filter(|p| (1..=128).contains(&p.len()))
            .ok_or(Error::Invalid)?;
        let mut lengths = Vec::new();
        for spec in specs {
            super::plans::capabilities(spec)?;
            let p: Projection = serde_json::from_value(spec.take()).map_err(|_| Error::Invalid)?;
            if p.avgdl < 0. {
                return Err(Error::Invalid);
            }
            lengths.push(Column::parse(p.lengths, ids.len(), |_| true)?);
            let m = Manifest {
                v: 3,
                analyser: profile.into(),
                count,
                avgdl: p.avgdl,
                docs: Map::new(),
                bm25: Params { k1: 0., b: 0. },
                shards: p.shards,
                trigrams: p.trigrams,
            };
            super::plans::validate_routes(&m)?;
            indexes.push(m);
        }
        Ok(Self {
            ordinals: ids.into_iter().enumerate().map(|(i, id)| (id, i)).collect(),
            fragments,
            lengths,
            scoring: Vec::new(),
        })
    }
    pub fn add_engine(&mut self, spec: &Value) -> Result<(), Error> {
        let p: Params = serde_json::from_value(spec["bm25"].clone()).map_err(|_| Error::Invalid)?;
        if p.k1 < 0. || !(0.0..=1.0).contains(&p.b) {
            return Err(Error::Invalid);
        }
        self.scoring.push(p);
        Ok(())
    }
    pub fn ordinal(&self, id: &str) -> Result<usize, Error> {
        self.ordinals.get(id).copied().ok_or(Error::Invalid)
    }
}

// Translate only schema identifiers. Application-defined plan and engine keys are opaque.
pub(super) const PROFILES: &[(&str, &str)] = &[
    ("simple", "simple-1"),
    ("identifier", "identifier-1"),
    ("unicode", "simple-2"),
    ("unicode-full", "simple-2-full"),
];
const FUSIONS: &[(&str, &str)] = &[
    ("rrf", "rrf-v1"),
    ("weighted-rrf", "weighted-rrf-v1"),
    ("sum", "sum-v1"),
    ("max", "max-v1"),
];

pub(super) fn translate_plans(plans: &mut Value, writing: bool) -> Result<(), Error> {
    for plan in plans.as_object_mut().ok_or(Error::Invalid)?.values_mut() {
        if let Some(id) = plan.get_mut("fusion") {
            let name = FUSIONS
                .iter()
                .find_map(|&(stable, legacy)| {
                    let (from, to) = if writing {
                        (legacy, stable)
                    } else {
                        (stable, legacy)
                    };
                    (id == from).then_some(to)
                })
                .ok_or(Error::Invalid)?;
            *id = name.into();
        }
    }
    Ok(())
}
pub(super) fn normalize(data: &mut Value) -> Result<(), Error> {
    let profile = PROFILES
        .iter()
        .find(|&&(name, _)| data["analyzer"] == name)
        .ok_or(Error::Invalid)?
        .1;
    data["analyzer"] = profile.into();
    for spec in data["engines"]
        .as_object_mut()
        .ok_or(Error::Invalid)?
        .values_mut()
    {
        let (kind, ranking) = match (spec["type"].as_str(), spec["ranking"].as_str()) {
            (Some("bm25"), Some("bm25")) => ("bm25-v1", "bm25-v1"),
            (Some("fields"), Some("best-field")) => ("fields-v1", "best-field-v1"),
            _ => return Err(Error::Invalid),
        };
        spec["type"] = kind.into();
        spec["ranking"] = ranking.into();
    }
    translate_plans(&mut data["plans"], false)
}
