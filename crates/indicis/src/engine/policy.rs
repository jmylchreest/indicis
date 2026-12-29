//! Client-controlled schema and opt-in ranking preferences.
use super::{
    Analyser, Deserialize, Error, Filter, Kind, Map, Order, Record, Request, Serialize, Weights,
};

/// Capabilities of one named field. Searchable string fields also need a positive boost.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // Independent permissions, each denied by default.
#[serde(deny_unknown_fields)]
pub struct FieldPolicy {
    /// Storage type.
    pub kind: Kind,
    /// Tokenisation profile. Omit for literal matching.
    #[serde(default)]
    #[serde(rename = "analyzer", alias = "analyser")]
    pub analyser: Option<Analyser>,
    /// Permit predicates and context preferences on this field.
    #[serde(default)]
    pub filter: bool,
    /// Permit numeric ordering.
    #[serde(default)]
    pub sort: bool,
    /// Permit public keyword groups or numeric distributions.
    #[serde(default)]
    pub aggregate: bool,
    /// Permit explicit retrieval of the raw field.
    #[serde(default)]
    pub project: bool,
    /// Permit match locations in this field.
    #[serde(default)]
    pub highlight: bool,
    /// Permit similarity searches on this vector.
    #[serde(default)]
    pub similarity: bool,
}

/// Add a relevance bonus when an eligible record matches this predicate.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preference {
    /// Exact labels, numeric ranges or Boolean expressions.
    pub filter: Filter,
    /// Nonnegative additive bonus.
    pub weight: f64,
}

/// Optional relevance bonuses. A request replaces the complete client default.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Context {
    /// Reference epoch second for recency, supplied by the caller.
    pub now: Option<i64>,
    /// Weight of exponentially decayed age.
    pub recency: f64,
    /// Weight of log2 of the eligible occurrence count.
    pub frequency: f64,
    /// Weight of adjacent, ordered fragments in the same field.
    pub proximity: f64,
    /// Bonuses by source identity.
    pub namespaces: Map<String, f64>,
    /// Record-level preferences, for example shell, directory or successful exit.
    pub preferences: Vec<Preference>,
}

/// Additive context contributions. No matched attribute values are included.
#[derive(Default, Serialize, Deserialize)]
pub struct Contributions {
    /// Age bonus.
    pub recency: f64,
    /// Eligible frequency bonus.
    pub frequency: f64,
    /// Ordered fragment bonus.
    pub proximity: f64,
    /// Source preference bonus.
    pub namespace: f64,
    /// Sum of matching predicates.
    pub preferences: f64,
}
impl Contributions {
    pub(super) fn total(&self) -> f64 {
        self.recency + self.frequency + self.proximity + self.namespace + self.preferences
    }
}

impl Kind {
    const fn string(&self) -> bool {
        matches!(self, Self::Text | Self::Path | Self::Keyword)
    }
    const fn labels(&self) -> bool {
        self.string() || matches!(self, Self::Keywords)
    }
    const fn measure(&self) -> bool {
        self.numeric() || matches!(self, Self::Integers)
    }
    const fn numeric(&self) -> bool {
        matches!(self, Self::Integer | Self::Timestamp | Self::Duration)
    }
}

impl Weights {
    pub(super) fn validate_policy(&self) -> Result<(), Error> {
        if let Some(fields) = &self.policy
            && (fields.len() > 258
                || fields.iter().any(|(name, f)| {
                    name.is_empty()
                        || name.len() > 256
                        || (name == "text" && f.kind != Kind::Text)
                        || (name == "time" && f.kind != Kind::Timestamp)
                        || (f.highlight || f.analyser.is_some()) && !f.kind.string()
                        || f.sort && !f.kind.numeric()
                        || f.aggregate && (!f.kind.measure() && !f.kind.labels() || name == "text")
                        || f.project && matches!(f.kind, Kind::Vector(_))
                        || f.similarity && !matches!(f.kind, Kind::Vector(_))
                        || matches!(f.kind, Kind::Vector(n) if !(1..=16384).contains(&n))
                })
                || self
                    .fields
                    .keys()
                    .any(|name| !fields.get(name).is_some_and(|f| f.kind.string())))
        {
            return Err(Error::Invalid);
        }
        if let Some(c) = &self.context {
            c.validate(self)?;
        }
        Ok(())
    }

    pub(super) fn check_record(&self, r: &Record) -> Result<(), Error> {
        r.validate()?;
        if let Some(fields) = &self.policy
            && (!r
                .fields
                .keys()
                .all(|name| fields.get(name).is_some_and(|f| f.kind.string()))
                || !r.numbers.iter().all(|(name, n)| {
                    fields
                        .get(name)
                        .is_some_and(|f| f.kind.numeric() && (f.kind != Kind::Duration || *n >= 0))
                })
                || !r.nulls.iter().all(|k| fields.contains_key(k))
                || !r
                    .tags
                    .keys()
                    .all(|k| fields.get(k).is_some_and(|f| f.kind == Kind::Keywords))
                || !r
                    .metrics
                    .keys()
                    .all(|k| fields.get(k).is_some_and(|f| f.kind == Kind::Integers))
                || !r
                    .blobs
                    .keys()
                    .all(|k| fields.get(k).is_some_and(|f| f.kind == Kind::Bytes))
                || !r.vectors.iter().all(|(name, v)| {
                    fields
                        .get(name)
                        .is_some_and(|f| f.kind == Kind::Vector(v.len()))
                }))
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    fn allows(&self, filter: &Filter) -> bool {
        let Some(fields) = &self.policy else {
            return true;
        };
        match filter {
            Filter::AnyRecord => true,
            Filter::Eq(k, _) | Filter::Prefix(k, _) | Filter::Contains(k, _) => {
                fields.get(k).is_some_and(|f| f.filter && f.kind.labels())
            }
            Filter::Range(k, _, _) => fields.get(k).is_some_and(|f| f.filter && f.kind.measure()),
            Filter::Exists(k) | Filter::Missing(k) | Filter::Null(k) => {
                fields.get(k).is_some_and(|f| f.filter)
            }
            Filter::Not(inner) => self.allows(inner),
            Filter::All(list) | Filter::Any(list) => list.iter().all(|f| self.allows(f)),
        }
    }

    pub(super) fn check_query(&self, q: &Request) -> Result<(), Error> {
        if q.select.len() > 64
            || q.facets.len() > 16
            || q.aggregate.as_ref().is_some_and(|a| a.by.len() > 4)
        {
            return Err(Error::Limit);
        }
        if q.has_output() {
            let fields = self.policy.as_ref().ok_or(Error::Invalid)?;
            let dimension = |k: &String| {
                fields
                    .get(k)
                    .is_some_and(|f| f.aggregate && f.kind.labels())
            };
            if !q
                .select
                .iter()
                .all(|k| fields.get(k).is_some_and(|f| f.project))
                || !q.facets.iter().all(dimension)
                || q.aggregate.as_ref().is_some_and(|a| {
                    !a.by.iter().all(dimension)
                        || a.metric.as_ref().is_some_and(|k| {
                            !fields
                                .get(k)
                                .is_some_and(|f| f.aggregate && f.kind.measure())
                        })
                })
            {
                return Err(Error::Invalid);
            }
        }
        if let Some(c) = &q.context {
            if q.order != Order::Relevance {
                return Err(Error::Invalid);
            }
            c.validate(self)?;
        }
        if let Some(fields) = &self.policy
            && (q.analyser.is_some()
                || !self.allows(&q.filter)
                || matches!(&q.order, Order::Desc(k) if !fields.get(k).is_some_and(|f| f.sort))
                || q.group.as_ref().is_some_and(|k| {
                    !fields
                        .get(k)
                        .is_some_and(|f| f.aggregate && f.kind.string())
                })
                || q.stats.as_ref().is_some_and(|k| {
                    !fields
                        .get(k)
                        .is_some_and(|f| f.aggregate && f.kind.measure())
                })
                || q.vector.as_ref().is_some_and(|v| {
                    !fields
                        .get(&v.field)
                        .is_some_and(|f| f.similarity && f.kind == Kind::Vector(v.values.len()))
                }))
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    pub(super) fn ranking<'a>(&'a self, q: &'a Request) -> Option<&'a Context> {
        if q.order == Order::Relevance {
            q.context.as_ref().or(self.context.as_ref())
        } else {
            None
        }
    }
}

impl Context {
    fn validate(&self, w: &Weights) -> Result<(), Error> {
        if self.preferences.len() > 32 || self.namespaces.len() > 256 {
            return Err(Error::Limit);
        }
        if self.recency > 0. && self.now.is_none()
            || self
                .namespaces
                .values()
                .copied()
                .chain(self.preferences.iter().map(|p| p.weight))
                .chain([self.recency, self.frequency, self.proximity])
                .any(|v| !(0.0..=1e12).contains(&v))
        {
            return Err(Error::Invalid);
        }
        let mut budget = 128;
        for p in &self.preferences {
            p.filter.validate(0, &mut budget)?;
            if !w.allows(&p.filter) {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }

    #[allow(clippy::cast_precision_loss)] // Context bonuses use approximate metrics only.
    pub(super) fn contributions(
        &self,
        r: super::Row<'_>,
        n: usize,
        half_life: f64,
        proximity: f64,
    ) -> Contributions {
        let age = self.now.unwrap_or(r.time).saturating_sub(r.time).max(0) as f64;
        Contributions {
            recency: self.recency * (-age / half_life).exp2(),
            frequency: self.frequency * (n as f64).log2(),
            proximity: self.proximity * proximity,
            namespace: self
                .namespaces
                .get(r.namespace)
                .copied()
                .unwrap_or_default(),
            preferences: self
                .preferences
                .iter()
                .filter(|p| p.filter.accepts_row(r))
                .map(|p| p.weight)
                .sum(),
        }
    }
}
