//! Field-local prefix expansion for policy-analysed text.
use super::{Derived, Restriction};
use std::collections::BTreeMap;

pub(super) type TermFields = BTreeMap<usize, BTreeMap<String, Vec<u16>>>;

#[derive(Default)]
pub(super) struct Dictionary {
    fields: TermFields,
    uncovered: Vec<u16>,
}

impl Dictionary {
    pub(super) fn parts(&self) -> (&TermFields, &[u16]) {
        (&self.fields, &self.uncovered)
    }
    pub(super) const fn from_parts(fields: TermFields, uncovered: Vec<u16>) -> Self {
        Self { fields, uncovered }
    }
}

impl Derived {
    pub(super) fn token(&mut self, field: usize, term: &str, row: u16, left: usize) -> Option<()> {
        if !self.dictionary.fields.contains_key(&field) {
            self.charge(128, left)?;
        }
        let dict = self.dictionary.fields.entry(field).or_default();
        let new = !dict.contains_key(term);
        let ids = dict.entry(term.to_owned()).or_default();
        let add = ids.last() != Some(&row);
        if add {
            ids.push(row);
        }
        if new {
            self.charge(144 + term.len(), left)?;
        }
        if add {
            self.charge(4, left)?;
        }
        Some(())
    }
    pub(super) fn uncovered(&mut self, row: u16, left: usize) -> Option<()> {
        if self.dictionary.uncovered.last() != Some(&row) {
            self.dictionary.uncovered.push(row);
            self.charge(4, left)?;
        }
        Some(())
    }
}

impl Dictionary {
    pub(super) fn candidates(&self, groups: &[Vec<Vec<&str>>]) -> Option<Restriction<'_>> {
        // Wide expansions cannot justify pruning on their own. Skip only the
        // overflowing AND factor so narrower terms in the same group still
        // restrict candidates instead of forcing a full-chunk scan.
        const PER_TERM_LIMIT: usize = 256;
        let mut branches = vec![];
        for group in groups {
            let mut terms = vec![];
            for choices in group {
                let mut remaining = PER_TERM_LIMIT;
                let mut overflowed = false;
                let mut alternatives = vec![Restriction::List(&self.uncovered)];
                for &choice in choices {
                    if choice.is_empty() || choice.contains(char::is_whitespace) {
                        overflowed = true;
                        break;
                    }
                    for field in self.fields.values() {
                        for (word, ids) in field.range::<str, _>((
                            std::ops::Bound::Included(choice),
                            std::ops::Bound::Unbounded,
                        )) {
                            if !word.starts_with(choice) {
                                break;
                            }
                            if let Some(left) = remaining.checked_sub(1) {
                                remaining = left;
                                alternatives.push(Restriction::List(ids));
                            } else {
                                overflowed = true;
                                break;
                            }
                        }
                        if overflowed {
                            break;
                        }
                    }
                    if overflowed {
                        break;
                    }
                }
                if !overflowed {
                    terms.push(Restriction::combine(alternatives, true));
                }
            }
            if terms.is_empty() {
                // An unrestricted OR branch means the union covers all rows.
                return None;
            }
            branches.push(Restriction::combine(terms, false));
        }
        (!branches.is_empty()).then(|| Restriction::combine(branches, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_prefix_skips_only_overflowing_term_and_keeps_narrow_term() {
        let mut derived = Derived::default();
        // 300 distinct terms sharing a broad prefix ("common_").
        for i in 0_u16..300 {
            derived
                .token(0, &format!("common_{i:03}"), i, usize::MAX)
                .expect("charge");
        }
        // One rare exact term on row 42.
        derived
            .token(0, "rare_target", 42, usize::MAX)
            .expect("charge");

        // Multi-term AND: broad term overflows 256 limit, rare term still restricts.
        let groups = vec![vec![vec!["common_"], vec!["rare_target"]]];
        let res = derived
            .dictionary
            .candidates(&groups)
            .expect("narrow term must still produce restriction");
        assert!(res.estimate() <= 2);
    }
}
