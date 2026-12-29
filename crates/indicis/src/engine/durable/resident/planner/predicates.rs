//! Field-local dictionaries retain exact values so negation never complements
//! a hash collision or a lossy lexical restriction.
use super::{Derived, Filter, Restriction};
use std::collections::BTreeMap;
use zeroize::Zeroize;

pub(super) struct Column {
    present: Vec<u64>,
    nulls: Vec<u64>,
    labels: BTreeMap<String, Vec<u16>>,
    numbers: BTreeMap<i64, Vec<u16>>,
}

pub(super) struct ColumnParts<'a> {
    pub present: &'a [u64],
    pub nulls: &'a [u64],
    pub labels: &'a BTreeMap<String, Vec<u16>>,
    pub numbers: &'a BTreeMap<i64, Vec<u16>>,
}

impl Column {
    pub(super) fn parts(&self) -> ColumnParts<'_> {
        ColumnParts {
            present: &self.present,
            nulls: &self.nulls,
            labels: &self.labels,
            numbers: &self.numbers,
        }
    }
    pub(super) const fn from_parts(
        present: Vec<u64>,
        nulls: Vec<u64>,
        labels: BTreeMap<String, Vec<u16>>,
        numbers: BTreeMap<i64, Vec<u16>>,
    ) -> Self {
        Self {
            present,
            nulls,
            labels,
            numbers,
        }
    }
}

impl Drop for Column {
    fn drop(&mut self) {
        while let Some((mut label, _)) = self.labels.pop_first() {
            label.zeroize();
        }
    }
}

fn set(bits: &mut [u64], id: u16) {
    bits[usize::from(id) / 64] |= 1 << (id % 64);
}

fn append<K: Ord>(map: &mut BTreeMap<K, Vec<u16>>, key: K, id: u16, key_bytes: usize) -> usize {
    let list = map.entry(key).or_default();
    let cost = if list.is_empty() { 96 + key_bytes } else { 0 };
    if list.last() == Some(&id) {
        return 0;
    }
    let cap = list.capacity();
    list.push(id);
    cost + (list.capacity() - cap) * size_of::<u16>()
}

impl Derived {
    fn column(&mut self, key: &str, id: u16, n: usize, left: usize) -> Option<&mut Column> {
        if !self.columns.contains_key(key) {
            let words = n.div_ceil(64);
            self.charge(96 + key.len() + size_of::<Column>() + 16 * words, left)?;
            self.columns.insert(
                key.into(),
                Column {
                    present: vec![0; words],
                    nulls: vec![0; words],
                    labels: BTreeMap::new(),
                    numbers: BTreeMap::new(),
                },
            );
        }
        let col = self.columns.get_mut(key)?;
        set(&mut col.present, id);
        Some(col)
    }

    pub(super) fn index_fields(
        &mut self,
        row: crate::engine::Row<'_>,
        weights: &super::Weights,
        id: u16,
        n: usize,
        left: usize,
    ) -> Option<()> {
        let r = row.attrs;
        let enabled = |key: &str| {
            weights
                .policy
                .as_ref()
                .is_none_or(|fields| fields.get(key).is_some_and(|field| field.filter))
        };
        for (key, values) in r.tags.iter().map(|(k, v)| (k.as_str(), v.as_slice())) {
            if !enabled(key) {
                continue;
            }
            self.column(key, id, n, left)?;
            for value in values {
                let cost = append(
                    &mut self.column(key, id, n, left)?.labels,
                    value.clone(),
                    id,
                    value.len(),
                );
                self.charge(cost, left)?;
            }
        }
        for (key, value) in r
            .fields
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .chain([("text", row.text)])
        {
            if !enabled(key) {
                continue;
            }
            let cost = append(
                &mut self.column(key, id, n, left)?.labels,
                value.into(),
                id,
                value.len(),
            );
            self.charge(cost, left)?;
        }
        for (key, values) in r
            .metrics
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_slice()))
            .chain(
                r.numbers
                    .iter()
                    .map(|(k, v)| (k.as_str(), std::slice::from_ref(v))),
            )
            .chain([("time", std::slice::from_ref(&row.time))])
        {
            if !enabled(key) {
                continue;
            }
            self.column(key, id, n, left)?;
            for &value in values {
                let cost = append(&mut self.column(key, id, n, left)?.numbers, value, id, 8);
                self.charge(cost, left)?;
            }
        }
        for key in r.vectors.keys().chain(r.blobs.keys()) {
            if !enabled(key) {
                continue;
            }
            self.column(key, id, n, left)?;
        }
        for key in &r.nulls {
            if !enabled(key) {
                continue;
            }
            set(&mut self.column(key, id, n, left)?.nulls, id);
        }
        Some(())
    }

    fn predicate_mask(&self, f: &Filter, n: usize) -> Vec<u64> {
        let mut mask = vec![0; n.div_ceil(64)];
        let mut include = |ids: &[u16]| {
            for &id in ids {
                set(&mut mask, id);
            }
        };
        match f {
            Filter::AnyRecord => mask.fill(!0),
            Filter::Eq(k, v) => {
                if let Some(ids) = self.columns.get(k).and_then(|c| c.labels.get(v)) {
                    include(ids);
                }
            }
            Filter::Prefix(k, v) => {
                if let Some(c) = self.columns.get(k) {
                    for (_, ids) in c
                        .labels
                        .range::<str, _>((
                            std::ops::Bound::Included(v.as_str()),
                            std::ops::Bound::Unbounded,
                        ))
                        .take_while(|(s, _)| s.starts_with(v))
                    {
                        include(ids);
                    }
                }
            }
            Filter::Contains(k, v) => {
                if let Some(c) = self.columns.get(k) {
                    for (_, ids) in c.labels.iter().filter(|(s, _)| s.contains(v)) {
                        include(ids);
                    }
                }
            }
            Filter::Range(k, low, high) => {
                if let Some(c) = self.columns.get(k) {
                    for (_, ids) in c.numbers.range(*low..=*high) {
                        include(ids);
                    }
                }
            }
            Filter::Null(k) | Filter::Exists(k) | Filter::Missing(k) => {
                if let Some(c) = self.columns.get(k) {
                    mask.copy_from_slice(if matches!(f, Filter::Null(_)) {
                        &c.nulls
                    } else {
                        &c.present
                    });
                }
                if matches!(f, Filter::Missing(_)) {
                    for word in &mut mask {
                        *word = !*word;
                    }
                }
            }
            Filter::Not(inner) => {
                mask = self.predicate_mask(inner, n);
                for word in &mut mask {
                    *word = !*word;
                }
            }
            Filter::Any(children) | Filter::All(children) => {
                let all = matches!(f, Filter::All(_));
                if all {
                    mask.fill(!0);
                }
                for child in children {
                    for (a, b) in mask.iter_mut().zip(self.predicate_mask(child, n)) {
                        if all {
                            *a &= b;
                        } else {
                            *a |= b;
                        }
                    }
                }
            }
        }
        mask
    }
    pub(super) fn filter(&self, f: &Filter, n: usize) -> Restriction<'_> {
        if let Filter::Eq(k, v) = f {
            return Restriction::List(
                self.columns
                    .get(k)
                    .and_then(|c| c.labels.get(v))
                    .map_or(&[], Vec::as_slice),
            );
        }
        let bits = self.predicate_mask(f, n);
        let ids = (0..n)
            .filter(|i| bits[i / 64] & (1 << (i % 64)) != 0)
            .filter_map(|i| u16::try_from(i).ok())
            .collect();
        Restriction::Owned(ids)
    }
}
