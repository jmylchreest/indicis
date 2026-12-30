mod subsequence;
use super::{Analyser, Deserialize, Error, Record, Serialize, Set, Weights, fold, fuzzy};
use zeroize::{Zeroize, Zeroizing};

/// Boolean eligibility predicates over attributes.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Filter {
    /// No constraint.
    #[default]
    AnyRecord,
    /// Inclusive numeric interval.
    Range(String, i64, i64),
    /// Exact keyword.
    Eq(String, String),
    /// Literal case-sensitive prefix of a string or tag.
    Prefix(String, String),
    /// Literal case-sensitive substring of a string or tag.
    Contains(String, String),
    /// Explicitly null.
    Null(String),
    /// Absent, excluding explicit nulls.
    Missing(String),
    /// Has an attribute, including a null or an empty list.
    Exists(String),
    /// All predicates.
    All(Vec<Self>),
    /// At least one predicate.
    Any(Vec<Self>),
    /// Complement.
    Not(Box<Self>),
}
impl Filter {
    pub(super) fn validate(&self, depth: usize, left: &mut usize) -> Result<(), Error> {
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
        self.accepts_text(r, &r.text)
    }
    pub(super) fn accepts_text(&self, r: &Record, text: &str) -> bool {
        self.accepts_row(super::Row { text, ..r.into() })
    }
    pub(super) fn accepts_row(&self, row: super::Row<'_>) -> bool {
        let r = row.attrs;
        match self {
            Self::AnyRecord => true,
            Self::Range(k, a, b) => row.measurements(k).any(|x| (*a..=*b).contains(&x)),
            Self::Eq(k, v) => {
                if k == "text" {
                    row.text == v
                } else {
                    r.fields.get(k) == Some(v) || r.tags.get(k).is_some_and(|t| t.contains(v))
                }
            }
            Self::Prefix(k, v) | Self::Contains(k, v) => {
                let test = |value: &str| {
                    if matches!(self, Self::Prefix(..)) {
                        value.starts_with(v)
                    } else {
                        value.contains(v)
                    }
                };
                if k == "text" {
                    test(row.text)
                } else {
                    r.fields.get(k).is_some_and(|s| test(s))
                        || r.tags
                            .get(k)
                            .is_some_and(|list| list.iter().any(|s| test(s)))
                }
            }
            Self::Exists(k) => r.present(k),
            Self::Missing(k) => !r.present(k),
            Self::Null(k) => r.nulls.contains(k),
            Self::All(v) => v.iter().all(|f| f.accepts_row(row)),
            Self::Any(v) => v.iter().any(|f| f.accepts_row(row)),
            Self::Not(f) => !f.accepts_row(row),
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
        self.score_slice(values).map(Some)
    }
    pub(super) fn score_slice(&self, values: &[f32]) -> Result<f64, Error> {
        if values.len() != self.values.len() {
            return Err(Error::Invalid);
        }
        let pairs = self
            .values
            .iter()
            .zip(values)
            .map(|(&x, &y)| (f64::from(x), f64::from(y)));
        match self.metric {
            Metric::Dot => Ok(pairs.fold(0., |sum, (x, y)| x.mul_add(y, sum))),
            Metric::L2 => Ok(-pairs
                .fold(0., |sum, (x, y)| (x - y).mul_add(x - y, sum))
                .sqrt()),
            Metric::Cosine => {
                let (mut dot, mut left, mut right) = (0., 0., 0.);
                for (x, y) in pairs {
                    dot = x.mul_add(y, dot);
                    left = x.mul_add(x, left);
                    right = y.mul_add(y, right);
                }
                if left * right > 0. {
                    Ok(dot / (left * right).sqrt())
                } else {
                    Err(Error::Invalid)
                }
            }
        }
    }
}
/// Total ordering, with stable source and ID tie breaks.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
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
#[allow(clippy::struct_excessive_bools)] // Independent wire options retain their JSON names.
pub struct Request {
    /// Public attributes to project on returned hits.
    #[serde(default)]
    pub select: Set<String>,
    /// Keyword fields to facet.
    #[serde(default)]
    pub facets: Set<String>,
    /// Nested grouped metrics.
    #[serde(default)]
    pub aggregate: Option<super::Aggregate>,
    /// Return a bounded score explanation for each hit on this page.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub explain: bool,
    /// Request original UTF-8 match spans.
    #[serde(default)]
    pub highlight: bool,
    /// Replace the client relevance preferences for this request.
    #[serde(default)]
    pub context: Option<super::Context>,
    /// Literal input unless syntax is enabled.
    #[serde(default)]
    pub text: String,
    /// Opt in to quoted phrases, OR, exclusions and anchors.
    #[serde(default)]
    pub syntax: bool,
    /// Match normalised token prefixes, optionally allowing typos.
    #[serde(default)]
    #[serde(rename = "analyzer", alias = "analyser")]
    pub analyser: Option<Analyser>,
    /// Rank ordered identifier abbreviations against primary text.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subsequence: bool,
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
            select: Set::new(),
            facets: Set::new(),
            aggregate: None,
            explain: false,
            highlight: false,
            context: None,
            text: String::new(),
            syntax: false,
            analyser: None,
            subsequence: false,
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
    variants: Vec<Variant>,
    value: String,
    negative: bool,
    start: bool,
    end: bool,
}
struct Variant {
    analyser: Analyser,
    needle: Zeroizing<String>,
    parts: Vec<crate::Token>,
}
pub(super) struct Plan(Vec<Vec<Term>>, Option<std::cell::Cell<(usize, usize)>>);
impl Plan {
    pub(super) fn track(&mut self) {
        self.1 = Some(std::cell::Cell::default());
    }
    pub(super) fn counts(&self) -> (usize, usize) {
        self.1.as_ref().map_or((0, 0), std::cell::Cell::get)
    }
}
impl Request {
    pub(super) fn has_output(&self) -> bool {
        !self.select.is_empty() || !self.facets.is_empty() || self.aggregate.is_some()
    }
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
        self.compile(false)
    }
    pub(super) fn plan_for(&self, weights: &Weights) -> Result<Plan, Error> {
        let analysed = weights.policy.as_ref().is_some_and(|fields| {
            fields.iter().any(|(name, f)| {
                f.analyser.is_some() && weights.fields.get(name).is_some_and(|w| *w > 0.)
            })
        });
        let mut plan = self.compile(analysed)?;
        weights.check_query(self)?;
        if self.subsequence {
            if !weights.fields.get("text").is_some_and(|w| *w > 0.) {
                return Err(Error::Invalid);
            }
            return Ok(plan);
        }
        if let Some(policy) = &weights.policy {
            for (key, weight) in &weights.fields {
                let Some(a) = policy.get(key).and_then(|p| p.analyser) else {
                    continue;
                };
                if *weight == 0. {
                    continue;
                }
                for t in plan.0.iter_mut().flatten() {
                    if !t.variants.iter().any(|v| v.analyser == a) {
                        let parts = if self.syntax {
                            Vec::new()
                        } else {
                            a.tokens(&t.value)
                        };
                        t.variants.push(Variant {
                            analyser: a,
                            needle: Zeroizing::new(if a.unicode17() {
                                a.normalise(&t.value)
                            } else {
                                fold(&t.value)
                            }),
                            parts,
                        });
                    }
                }
            }
        }
        Ok(plan)
    }
    fn compile(&self, analysed: bool) -> Result<Plan, Error> {
        if self.text.len() > 4096 || self.limit > 10000 || self.explain && self.limit > 128 {
            return Err(Error::Limit);
        }
        if self.width <= 0 || self.fuzzy && self.analyser.is_none() && !analysed {
            return Err(Error::Invalid);
        }
        self.filter.validate(0, &mut 128)?;
        if let Some(v) = &self.vector {
            validate_vector(&v.values)?;
            if matches!(v.metric, Metric::Cosine) && v.values.iter().all(|x| *x == 0.) {
                return Err(Error::Invalid);
            }
        }
        if self.subsequence {
            if self.syntax
                || self.analyser.is_some()
                || self.fuzzy
                || self.vector.is_some()
                || self.order != Order::Relevance
                || self.text.trim().is_empty()
            {
                return Err(Error::Invalid);
            }
            return Ok(Plan(vec![Vec::new()], None));
        }
        let mut sets = Vec::new();
        let mut terms = Vec::new();
        if self.syntax {
            self.parse_terms(&mut sets, &mut terms)?;
        } else if let Some(analyser) = self.analyser {
            for mut token in analyser.tokens(&self.text) {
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
        if self.analyser.is_some() || analysed {
            for t in sets.iter_mut().flatten() {
                if t.value.len() > 128 {
                    return Err(Error::Limit);
                }
                if !self.syntax || analysed {
                    continue;
                }
                let lower = self.analyser.unwrap_or_default().normalise(&t.value);
                t.value.zeroize();
                t.value = lower;
            }
        }
        // A negative lexical clause must never be bypassed by the vector branch.
        if self.vector.is_some() && sets.iter().flatten().any(|t| t.negative) {
            return Err(Error::Invalid);
        }
        Ok(Plan(sets, None))
    }
}
/// Half-open UTF-8 byte range in a caller-owned original field.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    /// Name of the field. Primary content uses text.
    pub field: String,
    /// Inclusive byte position.
    pub start: usize,
    /// Exclusive byte position.
    pub end: usize,
}

pub(super) struct Prepared {
    folded: Zeroizing<String>,
    tokens: Vec<crate::Token>,
}
impl Prepared {
    pub(super) fn new(a: Analyser, raw: &str) -> Self {
        let tokens = a.tokens(raw);
        let folded = if a.unicode17() {
            let mut value = String::with_capacity(raw.len());
            let mut cursor = 0;
            for token in &tokens {
                value.push_str(&raw[cursor..token.start]);
                value.push_str(&token.term);
                cursor = token.end;
            }
            value.push_str(&raw[cursor..]);
            value
        } else {
            fold(raw)
        };
        Self {
            tokens,
            folded: Zeroizing::new(folded),
        }
    }
    pub(super) fn bytes(&self) -> usize {
        self.folded.capacity()
            + self.tokens.capacity() * size_of::<crate::Token>()
            + self.tokens.iter().map(|t| t.term.capacity()).sum::<usize>()
    }
    pub(super) fn tokens(&self) -> &[crate::Token] {
        &self.tokens
    }
    pub(super) fn folded(&self) -> &str {
        self.folded.as_str()
    }
    pub(super) fn from_parts(folded: String, tokens: Vec<crate::Token>) -> Self {
        Self {
            folded: Zeroizing::new(folded),
            tokens,
        }
    }
}

struct Field<'a> {
    name: &'a str,
    raw: &'a str,
    weight: f64,
    cached: Option<&'a Prepared>,
    local: Option<Prepared>,
    analyser: Option<Analyser>,
    visible: bool,
}
impl Field<'_> {
    fn data(&self) -> Option<&Prepared> {
        self.cached.or(self.local.as_ref())
    }
    fn value(&self) -> &str {
        self.data().map_or(self.raw, |p| p.folded.as_str())
    }

    // Simple folding emits exactly one scalar per input scalar. Its UTF-8
    // width can change, so normalised byte offsets cannot be returned.
    fn original(&self, offset: usize, end: bool) -> usize {
        // NFC and case expansion can change the number of scalars. A partial
        // match inside a normalised word highlights its complete source span.
        if self.analyser.is_some_and(Analyser::unicode17) {
            let (mut raw, mut folded) = (0, 0);
            for token in self.data().into_iter().flat_map(|p| &p.tokens) {
                let start = folded + token.start - raw;
                if offset <= start {
                    return raw + offset - folded;
                }
                folded = start + token.term.len();
                if offset < folded {
                    return if end { token.end } else { token.start };
                }
                raw = token.end;
            }
            return (raw + offset - folded).min(self.raw.len());
        }
        if self.data().is_none() {
            return offset;
        }
        let n = self.value()[..offset].chars().count();
        self.raw
            .char_indices()
            .nth(n)
            .map_or(self.raw.len(), |(i, _)| i)
    }

    fn locate(&self, t: &Term, needle: &str, q: &Request) -> Option<(usize, usize)> {
        let value = self.value();
        if !t.start
            && !t.end
            && !needle.contains(char::is_whitespace)
            && let Some(tokens) = self.data().map(Prepared::tokens)
        {
            if let Some(tok) = tokens.iter().find(|v| v.term.starts_with(needle)) {
                if self.analyser.is_some_and(Analyser::unicode17) {
                    return Some((tok.start, tok.end));
                }
                let end = self.raw[tok.start..tok.end]
                    .char_indices()
                    .nth(needle.chars().count())
                    .map_or(tok.end, |(n, _)| tok.start + n);
                return Some((tok.start, end));
            }
            if q.fuzzy
                && let Some(tok) = tokens.iter().find(|v| fuzzy(needle, &v.term))
            {
                return Some((tok.start, tok.end));
            }
            // An identifier fragment such as HTTPClient can span two tokens.
            if q.analyser.is_none() && !q.syntax {
                let parts = &t
                    .variants
                    .iter()
                    .find(|v| Some(v.analyser) == self.analyser)?
                    .parts;
                if parts.len() < 2 || parts.len() > 64 {
                    return None;
                }
                let mut first = usize::MAX;
                let mut last = 0;
                for part in parts {
                    let tok = tokens
                        .iter()
                        .find(|v| v.start >= last && v.term.starts_with(&part.term))?;
                    first = first.min(tok.start);
                    last = tok.end;
                }
                return Some((first, last));
            }
            return None;
        }
        let start = match (t.start, t.end) {
            (true, true) => (value == needle).then_some(0)?,
            (true, false) => value.starts_with(needle).then_some(0)?,
            (false, true) => value.strip_suffix(needle)?.len(),
            _ => value.find(needle)?,
        };
        Some((
            self.original(start, false),
            self.original(start + needle.len(), true),
        ))
    }
}

#[derive(Default)]
pub(super) struct Evidence {
    pub score: f64,
    pub proximity: f64,
    pub spans: Vec<Span>,
}

impl Plan {
    pub(super) fn evaluate(
        &self,
        q: &Request,
        r: super::Row<'_>,
        w: &Weights,
        highlight: bool,
    ) -> Option<Evidence> {
        if q.subsequence {
            return subsequence::evaluate(&q.text, r.text, w, highlight);
        }
        if q.text.trim().is_empty() {
            return q.vector.is_none().then(Evidence::default);
        }
        let mut fields = w
            .fields
            .iter()
            .enumerate()
            .filter_map(|(i, (key, &weight))| {
                if weight == 0. {
                    return None;
                }
                let raw = if key == "text" {
                    r.text
                } else {
                    r.attrs.fields.get(key)?.as_str()
                };
                let rule = w.policy.as_ref().and_then(|map| map.get(key));
                let analyser = rule.map_or(q.analyser, |f| f.analyser);
                let cached = r.prepared.and_then(|entries| entries[i].as_ref());
                let local = if cached.is_none() {
                    analyser.map(|a| Prepared::new(a, raw))
                } else {
                    None
                };
                if let Some(counter) = &self.1 {
                    let (local_count, cached_count) = counter.get();
                    counter.set((
                        local_count + usize::from(local.is_some()),
                        cached_count + usize::from(cached.is_some()),
                    ));
                }
                Some(Field {
                    name: key,
                    raw,
                    weight,
                    analyser,
                    visible: rule.is_none_or(|f| f.highlight),
                    cached,
                    local,
                })
            });
        let evaluate = |values: &[Field<'_>]| {
            self.0
                .iter()
                .filter_map(|group| Self::group(group, values, q, w, highlight))
                .max_by(|a, b| a.score.total_cmp(&b.score))
        };
        // Avoid a heap allocation per verified row for narrow profiles.
        // Empty fields still participate in negative-only queries.
        if w.fields.len() > 3 {
            return evaluate(&fields.collect::<Vec<_>>());
        }
        let Some(first) = fields.next() else {
            return evaluate(&[]);
        };
        let Some(second) = fields.next() else {
            return evaluate(&[first]);
        };
        match fields.next() {
            Some(third) => evaluate(&[first, second, third]),
            None => evaluate(&[first, second]),
        }
    }

    #[allow(clippy::cast_precision_loss)] // Gaps are bounded by the 1 MiB field limit.
    fn group(
        group: &[Term],
        fields: &[Field<'_>],
        q: &Request,
        w: &Weights,
        highlight: bool,
    ) -> Option<Evidence> {
        let mut result = Evidence::default();
        let mut previous = None;
        for term in group {
            let mut best = None;
            for field in fields {
                let needle = term
                    .variants
                    .iter()
                    .find(|v| Some(v.analyser) == field.analyser)
                    .map_or(term.value.as_str(), |v| v.needle.as_str());
                let Some((start, end)) = field.locate(term, needle, q) else {
                    continue;
                };
                if term.negative {
                    return None;
                }
                let score = field.weight
                    * w.prefix.mul_add(
                        f64::from(field.value().starts_with(needle)),
                        w.exact.mul_add(f64::from(field.value() == needle), 1.),
                    );
                if best.is_none_or(|(old, _, _, _)| score > old) {
                    best = Some((score, field, start, end));
                }
            }
            if term.negative {
                continue;
            }
            let (score, field, start, end) = best?;
            result.score += score;
            if let Some((name, last)) = previous
                && name == field.name
                && start >= last
            {
                result.proximity += 1. / (1 + start - last) as f64;
            }
            previous = Some((field.name, end));
            if highlight && field.visible {
                result.spans.push(Span {
                    field: field.name.into(),
                    start,
                    end,
                });
            }
        }
        Some(result)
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
            && q.analyser.is_none()
            && w.policy.is_none()
            && w.fields.len() == 1
            && w.fields.get("text").is_some_and(|v| *v > 0.)
        {
            return self.0[0].iter().all(|t| r.text.contains(&t.value));
        }
        self.evaluate(q, r.into(), w, false).is_some()
    }
}
impl Drop for Filter {
    fn drop(&mut self) {
        match self {
            Self::Eq(_, v) => v.zeroize(),
            Self::Range(_, low, high) => {
                low.zeroize();
                high.zeroize();
            }
            _ => {}
        }
    }
}

// Each positive term must occur in some field. Include every spelling the
// evaluator can accept, including each required part of a split identifier.
// An empty group admits every row. Negative clauses stay with the verifier.
impl Plan {
    pub(super) fn requires_raw_match(&self) -> bool {
        self.0.iter().flatten().any(|t| {
            t.start
                || t.end
                || t.value.contains(char::is_whitespace)
                || t.variants
                    .iter()
                    .any(|v| v.needle.contains(char::is_whitespace))
        })
    }

    pub(super) fn restrictions(&self, fuzzy: bool) -> Vec<Vec<Vec<&str>>> {
        self.restriction_groups(fuzzy)
            .map(Iterator::collect)
            .collect()
    }

    // Paged readers need only a few probes. Keep the cross-product of
    // analysers and identifier parts lazy until a planner requests it.
    pub(super) fn restriction_groups(
        &self,
        fuzzy: bool,
    ) -> impl Iterator<Item = impl Iterator<Item = Vec<&str>>> {
        self.0.iter().map(move |group| {
            group
                .iter()
                .filter(|t| !t.negative)
                .flat_map(|t| {
                    // Each spelling must match either a whole token prefix
                    // or every component. Repeat whole alternatives for each
                    // component so mixed field policies remain lossless.
                    let count = t
                        .variants
                        .iter()
                        .map(|v| v.parts.len())
                        .max()
                        .unwrap_or(0)
                        .max(1);
                    (0..count).map(move |i| {
                        let mut choices = vec![t.value.as_str()];
                        for variant in &t.variants {
                            choices.push(variant.needle.as_str());
                            if variant.parts.len() > 1 {
                                choices.push(&variant.parts[i % variant.parts.len()].term);
                            }
                        }
                        choices
                    })
                })
                .filter_map(move |choices| {
                    if !fuzzy {
                        return Some(choices);
                    }
                    // With at most two scalar edits to a token prefix, one
                    // of three disjoint triples survives. A short spelling
                    // makes the entire clause optional.
                    let mut grams = Vec::new();
                    for word in choices {
                        let mut chars = word.char_indices();
                        let mut start = 0;
                        for _ in 0..3 {
                            let (offset, ch) = chars.nth(2)?;
                            let end = offset + ch.len_utf8();
                            grams.push(&word[start..end]);
                            start = end;
                        }
                    }
                    grams.sort_unstable();
                    grams.dedup();
                    Some(grams)
                })
        })
    }
}
