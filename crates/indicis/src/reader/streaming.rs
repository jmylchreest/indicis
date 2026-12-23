//! Merge sorted posting lists in document and then term order. Only complete
//! document scores may be discarded. Fusion still needs every candidate.
use super::{Candidate, Error, Manifest, Params};
use std::{
    cmp::{Ordering, Reverse},
    collections::BinaryHeap,
};

pub(super) fn compare(a: &Candidate, b: &Candidate) -> Ordering {
    b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id))
}

pub(super) fn rank(
    lists: &[&[(String, u32)]],
    m: &Manifest,
    params: &Params,
    limit: usize,
    document: impl Fn(&str) -> Result<(u32, bool), Error>,
) -> Result<Vec<Candidate>, Error> {
    let mut queue = BinaryHeap::new();
    let mut weights = Vec::with_capacity(lists.len());
    for (index, list) in lists.iter().enumerate() {
        weights.push(m.idf(list.len())?);
        if let Some((id, _)) = list.first() {
            queue.push(Reverse((id, index, 0usize)));
        }
    }
    let mut rows = Vec::new();
    while let Some(&Reverse((id, _, _))) = queue.peek() {
        let (len, eligible) = document(id)?;
        let mut score = 0.;
        while let Some(&Reverse((next, index, pos))) = queue.peek() {
            if next != id {
                break;
            }
            queue.pop();
            let list = lists[index];
            let n = list[pos].1;
            if n == 0 || n > len {
                return Err(Error::Invalid);
            }
            if eligible {
                params.add(&mut score, weights[index], n, len, m.avgdl)?;
            }
            if let Some((next, _)) = list.get(pos + 1) {
                queue.push(Reverse((next, index, pos + 1)));
            }
        }
        if eligible {
            rows.push(Candidate {
                id: id.clone(),
                score,
            });
            if rows.len() >= limit.saturating_mul(2) {
                rows.select_nth_unstable_by(limit, compare);
                rows.truncate(limit);
            }
        }
    }
    rows.sort_unstable_by(compare);
    rows.truncate(limit);
    Ok(rows)
}
