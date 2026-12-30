//! Compile untrusted manifest names to validated slots before any object I/O.
use super::{Manifest, Map, Set, safe};
use crate::{
    Analyser, Error,
    composition::{Candidate, Collection, Fusion, Ranking, candidates},
};
use serde_json::Value;

pub(super) struct Publication {
    pub indexes: Vec<Manifest>,
    pub pages: Option<Vec<super::pages::Pages>>,
    pub scoring: Vec<super::Params>,
    pub equality: Map<String, Map<String, String>>,
    pub layout: Option<super::compact::Layout>,
    pub engines: Vec<Stage>,
    plans: Map<String, Stage>,
}

pub(super) enum Stage {
    Single(usize),
    Merge(Fusion, Vec<Input>),
    Bm25f(Vec<Input>),
}

pub(super) struct Input {
    pub slot: usize,
    name: String,
    pub weight: f64,
}

impl Stage {
    pub fn run(
        &self,
        mut rank: impl FnMut(usize) -> Result<Vec<Candidate>, Error>,
    ) -> Result<Vec<Candidate>, Error> {
        match self {
            Self::Single(slot) => rank(*slot),
            // This engine needs raw term frequencies, never pre-ranked documents.
            Self::Bm25f(_) => Err(Error::Invalid),
            Self::Merge(fusion, parts) => {
                let inputs = parts
                    .iter()
                    .map(|part| {
                        Ok(Ranking {
                            engine: part.name.clone(),
                            weight: part.weight,
                            ranked: rank(part.slot)?,
                        })
                    })
                    .collect::<Result<_, Error>>()?;
                candidates(&Collection {
                    source: "static".into(),
                    fusion: *fusion,
                    inputs,
                })
            }
        }
    }

    fn slots(&self) -> Vec<usize> {
        match self {
            Self::Single(slot) => vec![*slot],
            Self::Merge(_, parts) | Self::Bm25f(parts) => parts.iter().map(|p| p.slot).collect(),
        }
    }
}

pub(super) fn identifier(id: &str) -> bool {
    id.len() <= 64
        && id.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

pub(super) fn capabilities(value: &Value) -> Result<(), Error> {
    if !value.is_object()
        || ["module", "script", "params"]
            .iter()
            .any(|k| value.get(k).is_some())
    {
        return Err(Error::Invalid);
    }
    for (key, max) in [("required", 0), ("optional", 32)] {
        if let Some(features) = value.get(key) {
            let list = features.as_array().ok_or(Error::Invalid)?;
            if list.len() > max || list.iter().any(|v| !v.as_str().is_some_and(identifier)) {
                return Err(Error::Invalid);
            }
        }
    }
    Ok(())
}

fn weight(v: &Value) -> Result<f64, Error> {
    v.as_f64()
        .filter(|w| *w > 0. && *w <= 100.)
        .ok_or(Error::Invalid)
}

fn projection(
    mut value: Value,
    profile: &str,
    indexes: &mut Vec<Manifest>,
) -> Result<usize, Error> {
    capabilities(&value)?;
    if ["engine", "ranking"]
        .iter()
        .any(|k| value.get(k).is_some_and(|v| v != "bm25-v1"))
    {
        return Err(Error::Invalid);
    }
    // Historical Go writers encoded empty routes as null.
    for key in ["shards", "trigrams"] {
        if value.get(key).is_some_and(Value::is_null) {
            value[key] = Value::Array(Vec::new());
        }
    }
    let m: Manifest = serde_json::from_value(value).map_err(|_| Error::Invalid)?;
    if m.v != 1
        || m.analyser != profile
        || m.count as usize != m.docs.len()
        || m.bm25.k1 < 0.
        || !(0.0..=1.0).contains(&m.bm25.b)
        || m.docs.values().any(|d| !safe(&d.frag))
        || m.avgdl < 0.
    {
        return Err(Error::Invalid);
    }
    validate_routes(&m)?;
    // Only the first projection supplies cards, so all others must agree.
    if let Some(first) = indexes.first()
        && (first.count != m.count
            || m.docs
                .iter()
                .any(|(id, d)| first.docs.get(id).is_none_or(|other| d.frag != other.frag)))
    {
        return Err(Error::Invalid);
    }
    let slot = indexes.len();
    indexes.push(m);
    Ok(slot)
}

fn shared_slot(reference: &Value, count: usize, used: &mut Set<usize>) -> Result<usize, Error> {
    let slot = reference
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n < count)
        .ok_or(Error::Invalid)?;
    used.insert(slot);
    Ok(slot)
}

fn engine(
    spec: &mut Value,
    shared: bool,
    mut resolve: impl FnMut(Value) -> Result<usize, Error>,
) -> Result<Stage, Error> {
    capabilities(spec)?;
    if spec["type"] == "bm25-v1" && spec["ranking"] == "bm25-v1" {
        return resolve(spec["index"].take()).map(Stage::Single);
    }
    let bm25f = shared && spec["ranking"] == "bm25f-v1";
    if spec["type"] != "fields-v1" || (!bm25f && spec["ranking"] != "best-field-v1") {
        return Err(Error::Invalid);
    }
    let fields = spec["fields"]
        .as_array_mut()
        .filter(|f| (1..=8).contains(&f.len()))
        .ok_or(Error::Invalid)?;
    let mut seen = Set::new();
    let mut parts = Vec::new();
    for field in fields {
        let name = field["name"]
            .as_str()
            .filter(|n| identifier(n))
            .ok_or(Error::Invalid)?
            .to_owned();
        if !seen.insert(name.clone()) {
            return Err(Error::Invalid);
        }
        let weight = weight(&field["weight"])?;
        let slot = resolve(field.get_mut("index").ok_or(Error::Invalid)?.take())?;
        parts.push(Input { slot, name, weight });
    }
    Ok(if bm25f {
        Stage::Bm25f(parts)
    } else {
        Stage::Merge(Fusion::Max, parts)
    })
}

fn plan(value: &Value, slots: &Map<String, usize>) -> Result<Stage, Error> {
    let keys = value.as_object().ok_or(Error::Invalid)?;
    if keys
        .keys()
        .any(|k| !matches!(k.as_str(), "engines" | "fusion" | "weights"))
    {
        return Err(Error::Invalid);
    }
    let ids = value["engines"]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= slots.len())
        .ok_or(Error::Invalid)?;
    if ids.len() == 1 {
        if keys.len() != 1 {
            return Err(Error::Invalid);
        }
        return slots
            .get(ids[0].as_str().ok_or(Error::Invalid)?)
            .copied()
            .map(Stage::Single)
            .ok_or(Error::Invalid);
    }
    let fusion: Fusion =
        serde_json::from_value(value["fusion"].clone()).map_err(|_| Error::Invalid)?;
    let weights = match fusion {
        Fusion::Rrf if !keys.contains_key("weights") => vec![1.; ids.len()],
        Fusion::Rrf => return Err(Error::Invalid),
        _ => value["weights"]
            .as_array()
            .filter(|v| v.len() == ids.len())
            .ok_or(Error::Invalid)?
            .iter()
            .map(weight)
            .collect::<Result<_, _>>()?,
    };
    let mut parts = Vec::new();
    let mut seen = Set::new();
    for (id, weight) in ids.iter().zip(weights) {
        let name = id.as_str().ok_or(Error::Invalid)?;
        let slot = *slots.get(name).ok_or(Error::Invalid)?;
        if !seen.insert(slot) {
            return Err(Error::Invalid);
        }
        parts.push(Input {
            slot,
            name: name.into(),
            weight,
        });
    }
    Ok(Stage::Merge(fusion, parts))
}

impl Publication {
    pub fn parse(mut data: Value) -> Result<(Self, Analyser), Error> {
        let shared = matches!(data["v"].as_u64(), Some(3 | 5));
        if shared {
            super::compact::normalize(&mut data)?;
        }
        capabilities(&data)?;
        let profile = data["analyzer"].as_str().ok_or(Error::Invalid)?.to_owned();
        let analyser = Analyser::from_static_id(&profile).ok_or(Error::Invalid)?;
        let mut equality = Map::<String, Map<String, String>>::new();
        let mut indexes = Vec::new();
        let mut pages = None;
        let mut scoring = Vec::new();
        let mut engines = Vec::new();
        let mut layout = None;
        let mut plans = Map::new();
        match data["v"].as_u64() {
            Some(4) => {
                let root: super::pages::Root =
                    serde_json::from_value(data).map_err(|_| Error::Invalid)?;
                let (index, trees) = root.unpack()?;
                indexes.push(index);
                pages = Some(vec![trees]);
                engines.push(Stage::Single(0));
                plans.insert("default".into(), Stage::Single(0));
            }
            Some(1) => {
                engines.push(Stage::Single(projection(data, &profile, &mut indexes)?));
                plans.insert("default".into(), Stage::Single(0));
            }
            Some(2 | 3 | 5) => {
                if data["v"] == 5 {
                    pages = Some(super::pages::collection(&mut data, &profile, &mut indexes)?);
                } else if shared {
                    layout = Some(super::compact::Layout::parse(
                        &mut data,
                        &profile,
                        &mut indexes,
                    )?);
                }
                let mut used = Set::new();
                let mut slots = Map::new();
                let specs = data["engines"]
                    .as_object_mut()
                    .filter(|m| (1..=16).contains(&m.len()))
                    .ok_or(Error::Invalid)?;
                for (id, spec) in specs {
                    if !identifier(id) {
                        return Err(Error::Invalid);
                    }
                    slots.insert(id.clone(), engines.len());
                    if shared {
                        scoring.push(super::compact::scoring(spec)?);
                        engines.push(engine(spec, shared, |reference| {
                            shared_slot(&reference, indexes.len(), &mut used)
                        })?);
                    } else {
                        engines.push(engine(spec, shared, |value| {
                            projection(value, &profile, &mut indexes)
                        })?);
                    }
                }
                if shared && used.len() != indexes.len() {
                    return Err(Error::Invalid);
                }
                plans = compile_plans(&data["plans"], &slots)?;
                if let Some(columns) = data.get_mut("equality") {
                    equality =
                        serde_json::from_value(columns.take()).map_err(|_| Error::Invalid)?;
                    let known = |id: &String| {
                        layout.as_ref().map_or_else(
                            || indexes[0].docs.contains_key(id),
                            |l| l.ordinals.contains_key(id),
                        )
                    };
                    if equality.len() > 32
                        || equality
                            .iter()
                            .any(|(name, rows)| !identifier(name) || !rows.keys().all(known))
                    {
                        return Err(Error::Invalid);
                    }
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok((
            Self {
                indexes,
                pages,
                scoring,
                equality,
                layout,
                engines,
                plans,
            },
            analyser,
        ))
    }
    pub fn plan(&self, name: &str) -> Result<&Stage, Error> {
        self.plans.get(name).ok_or(Error::Invalid)
    }
    pub fn routes(&self, name: &str) -> Result<Vec<usize>, Error> {
        Ok(self
            .plan(name)?
            .slots()
            .into_iter()
            .flat_map(|slot| self.engines[slot].slots())
            .collect())
    }
}

pub(super) fn compile_plans(
    choices: &Value,
    slots: &Map<String, usize>,
) -> Result<Map<String, Stage>, Error> {
    let mut plans = Map::new();
    let choices = choices
        .as_object()
        .filter(|m| m.contains_key("default") && m.len() <= 32)
        .ok_or(Error::Invalid)?;
    for (name, choice) in choices {
        if !identifier(name) {
            return Err(Error::Invalid);
        }
        plans.insert(name.clone(), plan(choice, slots)?);
    }
    Ok(plans)
}

pub(super) fn validate_routes(m: &Manifest) -> Result<(), Error> {
    for list in [&m.shards, &m.trigrams] {
        if list.iter().any(|s| s.lo > s.hi || !safe(&s.file))
            || list.windows(2).any(|w| w[0].hi >= w[1].lo)
        {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}
