//! Exact primary text equality fixes the lexical score. The built-in time
//! key is present on every record and preserves the remaining rank order.
use super::{CoverReader, Error, Filter, Map, Order, Request, Scan, compact};
use crate::{Hit, Results, Weights};
use std::{cmp::Reverse, collections::BinaryHeap};

type Candidate = (Reverse<i64>, String, String, u64, usize);

impl CoverReader {
    pub(in crate::engine::durable) fn ranked_text(
        &self,
        q: &Request,
        weights: &Weights,
        terms: &[&str],
        workspace: usize,
        allow: &impl Fn(&str, &str) -> bool,
        cancel: &impl Fn() -> bool,
    ) -> Result<Option<(Results, u64)>, Error> {
        let (Some(names), Filter::Eq(field, label)) = (&self.names, &q.filter) else {
            return Ok(None);
        };
        if field != "text"
            || self.label != "text"
            || self.number != "time"
            || terms.is_empty()
            || q.distinct
            || q.vector.is_some()
            || q.fuzzy
            || q.aggregate.is_some()
            || !q.facets.is_empty()
            || !q.select.iter().all(|name| names.contains(name))
            || !terms.iter().all(|t| label.contains(t))
            || workspace < 256 << 10
        {
            return Ok(None);
        }
        let mut scan = Scan::new(512);
        scan.key_limit = Some(16 << 10);
        let mut left = workspace - (192 << 10);
        let (top, total, examined) =
            match self.winners(q, label, &mut scan, &mut left, allow, cancel) {
                Err(Error::Limit) => return Ok(None),
                other => other?,
            };
        let lexical = super::super::direct::literal_score(label, terms, weights);
        let mut hits = Vec::new();
        left = left.min(16 << 20);
        for (Reverse(time), namespace, id, pos, len) in
            top.into_sorted_vec().into_iter().skip(q.offset)
        {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let mut fields = Map::new();
            if !q.select.is_empty() {
                if len > left {
                    return Ok(None);
                }
                let data = scan.data.read(&self.file, pos, len, self.table)?;
                fields = match compact::decode(data, names, label, &mut left) {
                    Err(Error::Limit) => return Ok(None),
                    res => res?,
                };
                fields.retain(|key, _| q.select.contains(key));
            }
            #[allow(clippy::cast_precision_loss)]
            // Same conversion as direct ranking after exact timestamp ordering.
            let score = if q.order == Order::Recent {
                time as f64
            } else {
                lexical * weights.lexical
            };
            hits.push(Hit {
                namespace,
                id,
                score,
                frequency: total,
                lexical: Some(lexical),
                fields,
                explanation: None,
                context: None,
                similarity: None,
                spans: Vec::new(),
            });
        }
        Ok(Some((
            Results {
                hits,
                total,
                unique: usize::from(total > 0),
                generation: 0,
                generations: Vec::new(),
                groups: Map::new(),
                summary: None,
                facets: Map::new(),
                aggregate: None,
            },
            examined,
        )))
    }
    fn winners(
        &self,
        q: &Request,
        label: &str,
        scan: &mut Scan,
        left: &mut usize,
        allow: &impl Fn(&str, &str) -> bool,
        cancel: &impl Fn() -> bool,
    ) -> Result<(BinaryHeap<Candidate>, usize, u64), Error> {
        let mut lo = 0;
        let mut hi = self.count;
        while lo < hi {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let mid = lo + (hi - lo) / 2;
            if self.scan_key(mid, scan)?.0.0.as_str() < label {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let k = if q.limit == 0 {
            0
        } else {
            q.offset.saturating_add(q.limit)
        };

        let mut top = BinaryHeap::<Candidate>::new();
        let mut total = 0usize;
        let mut examined = 0u64;

        for i in lo..self.count {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let ((text, time, ns, id), pos, len) = self.scan_key(i, scan)?;
            if text != label {
                break;
            }
            examined += 1;
            if q.namespaces.as_ref().is_some_and(|set| !set.contains(&ns)) || !allow(&ns, &id) {
                continue;
            }
            total += 1;
            let item = (Reverse(time), ns, id, pos, len);
            if k == 0 || top.len() == k && top.peek().is_some_and(|old| &item >= old) {
                continue;
            }
            if top.len() == k
                && let Some(old) = top.pop()
            {
                *left += cost(&old);
            }
            let Some(next) = left.checked_sub(cost(&item)) else {
                return Err(Error::Limit);
            };
            *left = next;
            top.push(item);
        }
        Ok((top, total, examined))
    }
}
const fn cost(row: &Candidate) -> usize {
    2 * size_of::<Candidate>() + size_of::<Hit>() + row.1.capacity() + row.2.capacity()
}
