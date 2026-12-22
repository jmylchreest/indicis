use super::{Candidate, Contributions, Order, Request, Span, Weights};
use serde::{Deserialize, Serialize};

/// Output-only score accounting. Contributions use the actual post-filter
/// fusion positions. No original field values or query fragments are retained.
#[derive(Serialize, Deserialize)]
pub struct Explanation {
    /// Weighted text or reciprocal rank contribution.
    pub lexical: f64,
    /// Weighted similarity or reciprocal rank contribution.
    pub vector: f64,
    /// Sum of the components in Hit.context.
    pub context: f64,
    /// One-based text position in fusion, zero when absent.
    pub lexical_rank: u32,
    /// One-based vector position in fusion, zero when absent.
    pub vector_rank: u32,
    /// Scoring transform or explicit order.
    pub transform: String,
    /// First comparison distinguishing this hit from its predecessor.
    pub decided_by: String,
    /// Winning fields with highlight permission, in first-match order.
    pub fields: Vec<String>,
    /// Additional public field names exceeded the display budget.
    pub truncated: bool,
}

impl Candidate<'_> {
    fn criterion(&self, order: &Order, previous: Option<&Self>) -> &'static str {
        let Some(p) = previous else {
            return "first";
        };
        match order {
            Order::Recent if self.r.time != p.r.time => return "time",
            Order::Desc(k) if self.r.number(k) != p.r.number(k) => return "attribute",
            Order::Recent | Order::Desc(_) => {}
            _ if !self.score.total_cmp(&p.score).is_eq() => return "score",
            _ if self.r.time != p.r.time => return "time",
            _ => {}
        }
        if self.r.namespace == p.r.namespace {
            "id"
        } else {
            "namespace"
        }
    }

    pub(super) fn explain(
        &self,
        q: &Request,
        w: &Weights,
        context: Option<&Contributions>,
        spans: &[Span],
        previous: Option<&Self>,
    ) -> Explanation {
        let mut fields = Vec::new();
        let mut truncated = false;
        for s in spans {
            if !fields.contains(&s.field) {
                if fields.len() == 8 || s.field.len() > 256 {
                    truncated = true;
                    continue;
                }
                fields.push(s.field.clone());
            }
        }
        let contribution = |raw: Option<f64>, rank: u32, weight: f64| {
            if q.order != Order::Relevance {
                0.
            } else if rank == 0 {
                raw.unwrap_or_default() * weight
            } else {
                weight / (f64::from(rank) + w.fusion)
            }
        };
        let transform = match &q.order {
            Order::Relevance if self.ranks != [0, 0] => "reciprocal_rank",
            Order::Relevance => "weighted",
            Order::Recent => "recent",
            Order::Desc(_) => "descending",
            Order::Frequency => "frequency",
            Order::Frecency(_) => "frecency",
        };
        Explanation {
            lexical: contribution(self.lexical, self.ranks[0], w.lexical),
            vector: contribution(self.similarity, self.ranks[1], w.vector),
            context: context.map_or(0., Contributions::total),
            lexical_rank: self.ranks[0],
            vector_rank: self.ranks[1],
            transform: transform.into(),
            decided_by: self.criterion(&q.order, previous).into(),
            fields,
            truncated,
        }
    }
}
