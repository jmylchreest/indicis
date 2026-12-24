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
        // Wide expansions and optional branches cannot justify pruning.
        // Discard this restriction as a whole, never truncate its union.
        let mut remaining = 256usize;
        let mut branches = vec![];
        for group in groups {
            let mut terms = vec![];
            for choices in group {
                let mut alternatives = vec![Restriction::List(&self.uncovered)];
                for &choice in choices {
                    if choice.is_empty() || choice.contains(char::is_whitespace) {
                        return None;
                    }
                    for field in self.fields.values() {
                        for (word, ids) in field.range::<str, _>((
                            std::ops::Bound::Included(choice),
                            std::ops::Bound::Unbounded,
                        )) {
                            if !word.starts_with(choice) {
                                break;
                            }
                            remaining = remaining.checked_sub(1)?;
                            alternatives.push(Restriction::List(ids));
                        }
                    }
                }
                terms.push(Restriction::combine(alternatives, true));
            }
            if terms.is_empty() {
                return None;
            }
            branches.push(Restriction::combine(terms, false));
        }
        (!branches.is_empty()).then(|| Restriction::combine(branches, true))
    }
}
