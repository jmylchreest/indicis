use super::{Analyzer, Deserialize, Error, Record, Serialize, Set, Weights, fold, fuzzy};
use zeroize::{Zeroize, Zeroizing};

/// Boolean eligibility predicates over attributes.
#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Filter {
    /// No constraint.
    #[default]
    AnyRecord,
    /// Inclusive numeric interval.
    Range(String, i64, i64),
    /// Exact keyword.
    Eq(String, String),
    /// Has an attribute.
    Exists(String),
    /// All predicates.
    All(Vec<Self>),
    /// At least one predicate.
    Any(Vec<Self>),
    /// Complement.
    Not(Box<Self>),
}
impl Filter {
    fn validate(&self, depth: usize, left: &mut usize) -> Result<(), Error> {
        if depth > 16 || *left == 0 {
            return Err(Error::Limit);
        }
        *left -= 1;
        match self {
            Self::Range(_, a, b) if a > b => Err(Error::Invalid),
            Self::All(v) | Self::Any(v) => v.iter().try_for_each(|f| f.validate(depth + 1, left)),
            Self::Not(f) => f.validate(depth + 1, left),
            _ => Ok(()),
        }
    }
    pub(super) fn accepts(&self, r: &Record) -> bool {
        match self {
            Self::AnyRecord => true,
            Self::Range(k, a, b) => r.number(k).is_some_and(|x| (*a..=*b).contains(&x)),
            Self::Eq(k, v) => r.fields.get(k) == Some(v),
            Self::Exists(k) => {
                r.fields.contains_key(k) || r.number(k).is_some() || r.vectors.contains_key(k)
            }
            Self::All(v) => v.iter().all(|f| f.accepts(r)),
            Self::Any(v) => v.iter().any(|f| f.accepts(r)),
            Self::Not(f) => !f.accepts(r),
        }
    }
}
/// Vector similarity function.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    /// Normalised dot product.
    Cosine,
    /// Inner product.
    Dot,
    /// Euclidean distance.
    L2,
}
/// Caller-provided query embedding.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Vector {
    /// Named embedding space.
    pub field: String,
    /// Finite coordinates.
    pub values: Vec<f32>,
    /// Comparison function.
    pub metric: Metric,
}
impl Drop for Vector {
    fn drop(&mut self) {
        self.values.zeroize();
    }
}
pub(super) fn validate_vector(v: &[f32]) -> Result<(), Error> {
    if v.is_empty() || v.len() > 16384 || v.iter().any(|x| !x.is_finite()) {
        return Err(Error::Invalid);
    }
    Ok(())
}
impl Vector {
    #[allow(clippy::many_single_char_names)]
    pub(super) fn score(&self, r: &Record) -> Result<Option<f64>, Error> {
        let Some(values) = r.vectors.get(&self.field) else {
            return Ok(None);
        };
        if values.len() != self.values.len() {
            return Err(Error::Invalid);
        }
        let (mut dot, mut a, mut b, mut dist) = (0., 0., 0., 0.);
        for (&x, &y) in self.values.iter().zip(values) {
            let (x, y) = (f64::from(x), f64::from(y));
            dot = x.mul_add(y, dot);
            a = x.mul_add(x, a);
            b = y.mul_add(y, b);
            dist = (x - y).mul_add(x - y, dist);
        }
        Ok(Some(match self.metric {
            Metric::Dot => dot,
            Metric::L2 => -dist.sqrt(),
            Metric::Cosine if a * b > 0. => dot / (a * b).sqrt(),
            Metric::Cosine => return Err(Error::Invalid),
        }))
    }
}
/// Total ordering, with stable source and ID tie breaks.
#[derive(Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    /// Weighted text, vector or reciprocal rank fusion.
    #[default]
    Relevance,
    /// Newest occurrence first.
    Recent,
    /// Most common first.
    Frequency,
    /// Sum of exponentially decayed repetitions, relative to this timestamp.
    Frecency(i64),
    /// Descending numeric attribute, missing last.
    Desc(String),
}
/// A bounded request. JSON and Rust share the same defaults.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Literal input unless syntax is enabled.
    #[serde(default)]
    pub text: String,
    /// Opt in to quoted phrases, OR, exclusions and anchors.
    #[serde(default)]
    pub syntax: bool,
    /// Match normalised token prefixes, optionally allowing typos.
    #[serde(default)]
    pub analyzer: Option<Analyzer>,
    /// Opt in to fuzzy token matching.
    #[serde(default)]
    pub fuzzy: bool,
    /// Application filters.
    #[serde(default)]
    pub filter: Filter,
    /// Explicit source selection. Empty selects none.
    #[serde(default)]
    pub namespaces: Option<Set<String>>,
    /// Required minimum revisions of installed, already authorised snapshots.
    #[serde(default)]
    pub minimum_revisions: std::collections::BTreeMap<String, u64>,
    /// Result order.
    #[serde(default)]
    pub order: Order,
    /// Collapse identical primary strings after ordering.
    #[serde(default)]
    pub distinct: bool,
    /// Number to skip.
    #[serde(default)]
    pub offset: usize,
    /// Number to return.
    #[serde(default = "page_size")]
    pub limit: usize,
    /// Optional exact nearest neighbour search.
    #[serde(default)]
    pub vector: Option<Vector>,
    /// Optional numeric field.
    #[serde(default)]
    pub stats: Option<String>,
    /// Positive histogram width.
    #[serde(default = "bucket_width")]
    pub width: i64,
    /// Public keyword to group by.
    #[serde(default)]
    pub group: Option<String>,
}
impl Default for Request {
    fn default() -> Self {
        Self {
            text: String::new(),
            syntax: false,
            analyzer: None,
            fuzzy: false,
            filter: Filter::default(),
            namespaces: None,
            minimum_revisions: std::collections::BTreeMap::new(),
            order: Order::default(),
            distinct: false,
            offset: 0,
            limit: 20,
            vector: None,
            stats: None,
            width: 1,
            group: None,
        }
    }
}
impl Drop for Request {
    fn drop(&mut self) {
        self.text.zeroize();
    }
}
#[derive(Default)]
struct Term {
    value: String,
    negative: bool,
    start: bool,
    end: bool,
}
pub(super) struct Plan(Vec<Vec<Term>>);
impl Request {
    /// Case-sensitive, unordered contiguous fragments.
    #[must_use]
    pub fn literal(text: &str) -> Self {
        let mut q = Self::default();
        q.text = text.into();
        q
    }
    /// Parse explicit query syntax.
    /// # Errors
    /// Rejects malformed expressions and excessive complexity.
    pub fn parse(text: &str) -> Result<Self, Error> {
        let mut q = Self::literal(text);
        q.syntax = true;
        q.plan()?;
        Ok(q)
    }
    fn parse_terms(&self, sets: &mut Vec<Vec<Term>>, terms: &mut Vec<Term>) -> Result<(), Error> {
        let mut quoted = false;
        let mut it = self.text.chars().peekable();
        let mut term = Term::default();
        while let Some(c) = it.next() {
            match c {
                '\\' => term.value.push(it.next().ok_or(Error::Invalid)?),
                '"' => quoted = !quoted,
                _ if quoted => term.value.push(c),
                '-' if term.value.is_empty() && !term.negative && it.peek() != Some(&'-') => {
                    term.negative = true;
                }
                '^' if term.value.is_empty() => term.start = true,
                '$' if it.peek().is_none_or(|c| c.is_whitespace() || *c == '|') => {
                    term.end = true;
                }
                _ if c.is_whitespace() || c == '|' => {
                    if !term.value.is_empty() {
                        terms.push(std::mem::take(&mut term));
                    } else if term.negative || term.start || term.end {
                        return Err(Error::Invalid);
                    }
                    if c == '|' {
                        if terms.is_empty() {
                            return Err(Error::Invalid);
                        }
                        sets.push(std::mem::take(terms));
                    }
                }
                _ => term.value.push(c),
            }
        }
        if quoted {
            return Err(Error::Invalid);
        }
        if !term.value.is_empty() {
            terms.push(term);
        } else if term.negative || term.start || term.end {
            return Err(Error::Invalid);
        }
        if terms.is_empty() && !self.text.trim().is_empty() {
            return Err(Error::Invalid);
        }
        Ok(())
    }
    pub(super) fn plan(&self) -> Result<Plan, Error> {
        if self.text.len() > 4096 || self.limit > 10000 {
            return Err(Error::Limit);
        }
        if self.width <= 0 || self.fuzzy && self.analyzer.is_none() {
            return Err(Error::Invalid);
        }
        self.filter.validate(0, &mut 128)?;
        if let Some(v) = &self.vector {
            validate_vector(&v.values)?;
            if matches!(v.metric, Metric::Cosine) && v.values.iter().all(|x| *x == 0.) {
                return Err(Error::Invalid);
            }
        }
        let mut sets = Vec::new();
        let mut terms = Vec::new();
        if self.syntax {
            self.parse_terms(&mut sets, &mut terms)?;
        } else if let Some(analyzer) = self.analyzer {
            for mut token in analyzer.tokens(&self.text) {
                if terms.len() == 64 {
                    return Err(Error::Limit);
                }
                let mut term = Term::default();
                term.value = std::mem::take(&mut token.term);
                terms.push(term);
            }
            if terms.is_empty() && !self.text.trim().is_empty() {
                return Err(Error::Invalid);
            }
        } else {
            terms.extend(self.text.split_whitespace().map(|s| {
                let mut t = Term::default();
                t.value = s.into();
                t
            }));
        }
        sets.push(terms);
        if sets.iter().map(Vec::len).sum::<usize>() > 64 {
            return Err(Error::Limit);
        }
        if self.analyzer.is_some() {
            for t in sets.iter_mut().flatten() {
                if t.value.len() > 128 {
                    return Err(Error::Limit);
                }
                if !self.syntax {
                    continue;
                }
                let lower = fold(&t.value);
                t.value.zeroize();
                t.value = lower;
            }
        }
        // A negative lexical clause must never be bypassed by the vector branch.
        if self.vector.is_some() && sets.iter().flatten().any(|t| t.negative) {
            return Err(Error::Invalid);
        }
        Ok(Plan(sets))
    }
}
impl Plan {
    pub(super) fn score(&self, q: &Request, r: &Record, w: &Weights) -> Option<f64> {
        if q.text.trim().is_empty() {
            return q.vector.is_none().then_some(0.);
        }
        let mut fields = Vec::new();
        for (key, &weight) in &w.fields {
            if weight == 0. {
                continue;
            }
            let Some(value) = (if key == "text" {
                Some(&r.text)
            } else {
                r.fields.get(key)
            }) else {
                continue;
            };
            let normalised = q.analyzer.map(|_| Zeroizing::new(fold(value)));
            let tokens = q.analyzer.map(|a| a.tokens(value));
            fields.push((value, weight, normalised, tokens));
        }
        self.0
            .iter()
            .filter_map(|group| {
                let mut sum = 0.;
                for t in group {
                    let mut best: f64 = 0.;
                    for (raw, weight, normalised, tokens) in &fields {
                        let value = normalised.as_deref().unwrap_or(raw);
                        let hit = if t.start || t.end || t.value.contains(char::is_whitespace) {
                            match (t.start, t.end) {
                                (true, true) => value == &t.value,
                                (true, false) => value.starts_with(&t.value),
                                (false, true) => value.ends_with(&t.value),
                                _ => value.contains(&t.value),
                            }
                        } else if let Some(terms) = tokens {
                            terms.iter().any(|token| {
                                token.term.starts_with(&t.value)
                                    || q.fuzzy && fuzzy(&t.value, &token.term)
                            })
                        } else {
                            value.contains(&t.value)
                        };
                        if hit {
                            best = best.max(
                                weight
                                    * w.prefix.mul_add(
                                        f64::from(value.starts_with(&t.value)),
                                        w.exact.mul_add(f64::from(value == &t.value), 1.),
                                    ),
                            );
                        }
                    }
                    if (best > 0.) == t.negative {
                        return None;
                    }
                    sum += best;
                }
                Some(sum)
            })
            .max_by(f64::total_cmp)
    }
}
const fn page_size() -> usize {
    20
}
const fn bucket_width() -> i64 {
    1
}
impl Drop for Term {
    fn drop(&mut self) {
        self.value.zeroize();
    }
}
impl Plan {
    pub(super) fn matches(&self, q: &Request, r: &Record, w: &Weights) -> bool {
        if !q.syntax
            && q.analyzer.is_none()
            && w.fields.len() == 1
            && w.fields.get("text").is_some_and(|v| *v > 0.)
        {
            return self.0[0].iter().all(|t| r.text.contains(&t.value));
        }
        self.score(q, r, w).is_some()
    }
}
impl Drop for Filter {
    fn drop(&mut self) {
        if let Self::Eq(_, v) = self {
            v.zeroize();
        }
    }
}
