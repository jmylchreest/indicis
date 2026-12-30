//! IMFP stores raw bytes. Each group below is a necessary disjunction of
//! byte trigrams, including matches that exist only in an analysed field.
use super::{Error, Segment, Storage, Zeroizing};
use crate::engine::query::Plan;

type Gram = [u8; 3];
type Group = Zeroizing<Vec<Gram>>;
pub(in crate::engine::durable) struct Folded(Vec<Group>);

// Simple folding keeps the first lowercase scalar. Two non-ASCII scalars
// can produce ASCII. For wider spellings any three consecutive bytes are
// sufficient, including a range ending inside a scalar.
fn aliases(c: u8) -> impl Iterator<Item = char> {
    let lower = c.to_ascii_lowercase();
    let extra = match lower {
        b'i' => Some('İ'),
        b'k' => Some('\u{212a}'),
        _ => None,
    };
    std::iter::once(char::from(lower))
        .chain(
            lower
                .is_ascii_lowercase()
                .then(|| char::from(lower.to_ascii_uppercase())),
        )
        .chain(extra)
}

fn expand(gram: Gram, out: &mut Group) {
    for a in aliases(gram[0]) {
        for b in aliases(gram[1]) {
            for c in aliases(gram[2]) {
                let mut buf = [0; 12];
                let first = a.encode_utf8(&mut buf).len();
                let second = first + b.encode_utf8(&mut buf[first..]).len();
                c.encode_utf8(&mut buf[second..]);
                out.push([buf[0], buf[1], buf[2]]);
            }
        }
    }
}

impl Folded {
    pub(in crate::engine::durable) fn new(plan: &Plan, fuzzy: bool) -> Option<Self> {
        const MAX: usize = 12;
        let mut groups = plan.restriction_groups(fuzzy);
        let clauses = groups.next()?;
        if groups.next().is_some() {
            return None;
        }
        let mut probes = Vec::new();
        // Bound dictionary work independently of query length. Omitting a
        // requirement can only admit extra rows. Never omit an alternative.
        for choices in clauses {
            if fuzzy {
                // The shared planner supplies surviving triples for every
                // spelling. Non-ASCII triples need a different inverse fold.
                if choices.len() > MAX || choices.iter().any(|s| !s.is_ascii()) {
                    continue;
                }
                let mut group = Group::default();
                for spelling in choices {
                    expand(*spelling.as_bytes().first_chunk()?, &mut group);
                }
                group.sort_unstable();
                group.dedup();
                probes.push(group);
            } else {
                // An identifier can match as ordered token prefixes with
                // arbitrary intervening bytes. Only probe grams shared by
                // the literal, whole prefix and component alternatives.
                let shortest = choices.iter().min_by_key(|s| s.len())?;
                for window in shortest.as_bytes().windows(3).rev() {
                    if !window.is_ascii()
                        || !choices.iter().all(|s| {
                            s.as_bytes()
                                .windows(3)
                                .any(|w| w.eq_ignore_ascii_case(window))
                        })
                    {
                        continue;
                    }
                    let mut group = Group::default();
                    expand(*window.first_chunk()?, &mut group);
                    group.sort_unstable();
                    group.dedup();
                    if !probes.contains(&group) {
                        probes.push(group);
                    }
                    if probes.len() == MAX {
                        break;
                    }
                }
            }
            if probes.len() == MAX {
                break;
            }
        }
        (!probes.is_empty()).then_some(Self(probes))
    }
}

impl Segment {
    pub(in crate::engine::durable) fn folded_candidates(
        &self,
        store: &impl Storage,
        query: &Folded,
        workspace: usize,
        reads: &mut usize,
    ) -> Result<Option<Vec<u32>>, Error> {
        if self.runs() {
            return self.candidates(store, &query.0[0], workspace, reads);
        }
        // Pick the cheapest complete union from packed dictionary lengths
        // before fetching any list pages. One byte per ordinal is a lower
        // bound, so this also caps scratch space even with duplicate hits.
        let mut best = Vec::new();
        let mut lists = Vec::new();
        let mut bound = usize::MAX;
        for group in &query.0 {
            lists.clear();
            let mut bytes = 0;
            for gram in group.iter() {
                let range = self.list(gram)?;
                bytes += range.len();
                if bytes >= bound {
                    break;
                }
                if !range.is_empty() {
                    lists.push(range);
                }
            }
            if bytes == 0 {
                return Ok(Some(Vec::new()));
            }
            if bytes < bound {
                bound = bytes;
                std::mem::swap(&mut best, &mut lists);
            }
        }
        if bound > workspace / size_of::<u32>() {
            return Ok(None);
        }
        let mut hits = Vec::with_capacity(bound);
        let mut cached = None;
        for range in best {
            self.visit_list(store, range, &mut cached, reads, |id| {
                hits.push(id);
                true
            })?;
        }
        hits.sort_unstable();
        hits.dedup();
        Ok(Some(hits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverse_fold_covers_every_ascii_result() {
        for c in char::MIN..=char::MAX {
            let lower = c.to_lowercase().next().expect("first lowercase scalar");
            if lower.is_ascii() {
                assert!(aliases(lower as u8).any(|v| v == c), "{c:?}");
            }
        }
    }
}
