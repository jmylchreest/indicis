//! IRB6 extends IRB5 with sparse opaque byte columns after the vector rows.
//! Numeric and string columns borrow the decompressed buffer during search.
use super::fragments::Fragments;
use super::{Error, Map, Record, Zeroizing, gram};
use std::io::Read;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Format {
    Irb2,
    Irb3,
    Irb4,
    Irb5,
    Irb6,
}
pub(super) const ROWS: usize = 4096;
const PAGE: usize = 64;

fn put(out: &mut Vec<u8>, n: usize) -> Result<(), Error> {
    out.extend(u32::try_from(n).map_err(|_| Error::Limit)?.to_le_bytes());
    Ok(())
}
fn string(out: &mut Vec<u8>, s: &str) -> Result<(), Error> {
    put(out, s.len())?;
    out.extend(s.as_bytes());
    Ok(())
}
fn sparse_bytes(out: &mut Vec<u8>, columns: Map<&str, Vec<(usize, &[u8])>>) -> Result<(), Error> {
    put(out, columns.len())?;
    for (key, column) in columns {
        string(out, key)?;
        put(out, column.len())?;
        for (i, bytes) in column {
            put(out, i)?;
            put(out, bytes.len())?;
            out.extend_from_slice(bytes);
        }
    }
    Ok(())
}
fn postings<'a>(texts: impl Iterator<Item = &'a str>, count: usize) -> Vec<(u16, u64)> {
    if count <= PAGE {
        return Vec::new();
    }
    let mut masks = Zeroizing::new(vec![0u64; 16384]);
    let mut previous: &[u8] = &[];
    for (i, s) in texts.enumerate() {
        if i % PAGE == 0 {
            previous = &[];
        }
        for t in super::new_trigrams(previous, s.as_bytes()) {
            masks[gram(t)] |= 1 << (i / PAGE);
        }
        previous = s.as_bytes();
    }
    let all = count.div_ceil(PAGE);
    masks
        .iter()
        .enumerate()
        .filter(|(_, m)| **m != 0 && (m.count_ones() as usize) * 2 <= all)
        .take(count / 4)
        .filter_map(|(k, m)| Some((u16::try_from(k).ok()?, *m)))
        .collect()
}

// One list per case-sensitive whitespace term. The reader verifies fragments
// inside terms so punctuation and Unicode retain literal search semantics.
fn dictionary<'a>(rows: impl Iterator<Item = &'a str>) -> Result<Zeroizing<Vec<u8>>, Error> {
    let mut groups = Map::<&str, (usize, Vec<u16>)>::new();
    for (i, text) in rows.enumerate() {
        let id = u16::try_from(i).map_err(|_| Error::Limit)?;
        for term in text.split_whitespace() {
            let (_, list) = groups.entry(term).or_insert_with(|| {
                // split_whitespace yields contiguous subslices of text.
                (term.as_ptr() as usize - text.as_ptr() as usize, Vec::new())
            });
            if list.last() != Some(&id) {
                list.push(id);
            }
        }
    }
    let mut data = Zeroizing::new(Vec::new());
    // Reference the first occurrence instead of duplicating each term.
    let mut previous = 0u16;
    for (_, (offset, ids)) in groups {
        put(&mut data, offset)?;
        data.extend(
            u16::try_from(ids.len())
                .map_err(|_| Error::Limit)?
                .to_le_bytes(),
        );
        for id in ids {
            data.extend(id.wrapping_sub(previous).to_le_bytes());
            previous = id;
        }
    }
    Ok(data)
}
pub(in crate::engine) use super::super::estimated_size;
pub(super) fn encode(rows: &[&Record]) -> Result<Zeroizing<Vec<u8>>, Error> {
    if rows.is_empty() || rows.len() > ROWS {
        return Err(Error::Limit);
    }
    let mut buf = Zeroizing::new(b"IRB5".to_vec());
    let out = &mut *buf;
    put(out, rows.len())?;
    for r in rows {
        string(out, &r.namespace)?;
    }
    for r in rows {
        string(out, &r.id)?;
    }
    for r in rows {
        string(out, &r.text)?;
    }
    for r in rows {
        out.extend(r.time.to_le_bytes());
    }
    let lists = postings(rows.iter().map(|r| r.text.as_str()), rows.len());
    put(out, lists.len())?;
    for (key, mask) in lists {
        out.extend(key.to_le_bytes());
        out.extend(mask.to_le_bytes());
    }
    let fragments =
        Fragments::build(&rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>()).encode();
    put(out, fragments.len())?;
    out.extend_from_slice(&fragments);
    let dict = dictionary(rows.iter().map(|r| r.text.as_str()))?;
    put(out, dict.len())?;
    out.extend_from_slice(&dict);
    let mut fields = Map::<&str, Vec<(usize, &[u8])>>::new();
    let mut blobs = Map::<&str, Vec<(usize, &[u8])>>::new();
    let mut numbers = Map::<&str, Vec<(usize, i64)>>::new();
    let mut extras = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        for (k, v) in &r.fields {
            fields.entry(k).or_default().push((i, v.as_bytes()));
        }
        for (k, v) in &r.blobs {
            blobs.entry(k).or_default().push((i, v));
        }
        for (k, v) in &r.numbers {
            numbers.entry(k).or_default().push((i, *v));
        }
        if !(r.tags.is_empty() && r.metrics.is_empty() && r.nulls.is_empty()) {
            extras.push((i, *r));
        }
    }
    sparse_bytes(out, fields)?;
    put(out, numbers.len())?;
    for (k, col) in numbers {
        string(out, k)?;
        put(out, col.len())?;
        for (i, v) in col {
            put(out, i)?;
            out.extend(v.to_le_bytes());
        }
    }
    put(out, extras.len())?;
    for (i, r) in extras {
        put(out, i)?;
        let bytes = Zeroizing::new(
            serde_json::to_vec(&(&r.tags, &r.metrics, &r.nulls)).map_err(|_| Error::Invalid)?,
        );
        put(out, bytes.len())?;
        out.extend_from_slice(&bytes);
    }
    for r in rows {
        put(out, r.vectors.len())?;
        for (k, values) in &r.vectors {
            string(out, k)?;
            put(out, values.len())?;
            for value in values {
                out.extend(value.to_le_bytes());
            }
        }
    }
    if !blobs.is_empty() {
        out[..4].copy_from_slice(b"IRB6");
        sparse_bytes(out, blobs)?;
    }
    Ok(buf)
}
#[derive(Clone, Copy)]
struct Input<'a>(&'a [u8]);
impl<'a> Input<'a> {
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let mut bytes = [0; N];
        self.0.read_exact(&mut bytes).map_err(|_| Error::Invalid)?;
        Ok(bytes)
    }
    fn size(&mut self) -> Result<usize, Error> {
        Ok(u32::from_le_bytes(self.fixed()?) as usize)
    }
    fn blob(&mut self) -> Result<&'a [u8], Error> {
        let n = self.size()?;
        let (s, rest) = self.0.split_at_checked(n).ok_or(Error::Invalid)?;
        self.0 = rest;
        Ok(s)
    }
    fn text(&mut self) -> Result<&'a str, Error> {
        std::str::from_utf8(self.blob()?).map_err(|_| Error::Invalid)
    }
    fn integer(&mut self) -> Result<i64, Error> {
        Ok(i64::from_le_bytes(self.fixed()?))
    }
}
#[derive(Clone, Copy)]
pub(super) struct Row<'a> {
    pub ns: &'a str,
    pub id: &'a str,
    pub text: &'a str,
    pub time: i64,
}
pub(super) struct Page<'a> {
    pub rows: Vec<Row<'a>>,
    lists: Vec<(u16, u64)>,
    pub fragments: Fragments,
    pub ordered: bool,
    format: Format,
    terms: Option<&'a [u8]>,
    tail: Input<'a>,
}
#[derive(Clone, Copy)]
pub(super) enum Columns<'a> {
    All,
    Candidates(&'a crate::Request, Option<&'a crate::Weights>),
    Projection(&'a crate::Request),
    Vector(&'a str),
}

impl Columns<'_> {
    fn needed(self, key: &str) -> bool {
        match self {
            Self::All | Self::Projection(_) => true,
            Self::Candidates(q, weights) => {
                q.aggregate.is_some()
                    || q.facets.contains(key)
                    || Page::needs(&q.filter, key)
                    || weights.is_some_and(|w| w.fields.contains_key(key))
                    || q.vector.as_ref().is_some_and(|v| v.field == key)
            }
            Self::Vector(field) => key == field,
        }
    }
}

/// Offsets are valid only for the same complete, verified backing buffer.
pub(super) struct RowIndex {
    columns: Zeroizing<Box<[[u32; 3]]>>,
    times: usize,
    tail: usize,
    format: Format,
}
impl RowIndex {
    pub const fn extra(count: usize) -> usize {
        count * size_of::<[u32; 3]>()
    }
    pub fn selected(
        &self,
        bytes: &[u8],
        candidates: impl Iterator<Item = usize>,
        target: Option<(&str, &str)>,
        columns: Columns<'_>,
    ) -> Result<Vec<Record>, Error> {
        let mut positions = Vec::new();
        let mut out = Vec::new();
        let input = |offset: usize| bytes.get(offset..).map(Input).ok_or(Error::Invalid);
        for i in candidates {
            let [ns, id, text] = *self.columns.get(i).ok_or(Error::Invalid)?;
            let pair = (input(ns as usize)?.text()?, input(id as usize)?.text()?);
            if target.is_some_and(|key| pair != key) {
                continue;
            }
            let mut row = Record::new(pair.0, pair.1, input(text as usize)?.text()?);
            row.time = input(self.times + i * 8)?.integer()?;
            positions.push(i);
            out.push(row);
        }
        if !out.is_empty() {
            Page::decode_columns(
                input(self.tail)?,
                self.columns.len(),
                self.format,
                &mut out,
                |i| positions.binary_search(&i).ok(),
                columns,
            )?;
        }
        Ok(out)
    }
}
impl<'a> Page<'a> {
    pub fn open(bytes: &'a [u8], count: usize) -> Result<Self, Error> {
        let (magic, rest) = bytes.split_at_checked(4).ok_or(Error::Invalid)?;
        let format = match magic {
            b"IRB2" => Format::Irb2,
            b"IRB3" => Format::Irb3,
            b"IRB4" => Format::Irb4,
            b"IRB5" => Format::Irb5,
            b"IRB6" => Format::Irb6,
            _ => return Err(Error::Invalid),
        };
        let ordered = format >= Format::Irb4;
        let mut input = Input(rest);
        if !(1..=ROWS).contains(&count) || input.size()? != count {
            return Err(Error::Invalid);
        }
        let mut rows = Vec::with_capacity(count);
        for _ in 0..count {
            rows.push(Row {
                ns: input.text()?,
                id: "",
                text: "",
                time: 0,
            });
        }
        for r in &mut rows {
            r.id = input.text()?;
        }
        for r in &mut rows {
            r.text = input.text()?;
        }
        for r in &mut rows {
            r.time = input.integer()?;
            if r.id.is_empty()
                || r.ns.is_empty()
                || r.id.len() > 1024
                || r.ns.len() > 256
                || r.text.len() > 1 << 20
            {
                return Err(Error::Invalid);
            }
        }
        if ordered
            && rows.windows(2).any(|pair| {
                let [a, b] = [pair[0], pair[1]];
                (std::cmp::Reverse(a.time), a.ns, a.id) > (std::cmp::Reverse(b.time), b.ns, b.id)
            })
        {
            return Err(Error::Invalid);
        }
        let n = input.size()?;
        if n > count / 4 {
            return Err(Error::Invalid);
        }
        let mut lists = Vec::with_capacity(n);
        for _ in 0..n {
            lists.push((
                u16::from_le_bytes(input.fixed()?),
                u64::from_le_bytes(input.fixed()?),
            ));
        }
        if lists.windows(2).any(|v| v[0].0 >= v[1].0) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            rows,
            lists,
            ordered,
            format,
            fragments: if ordered {
                Fragments::decode(input.blob()?, count)?
            } else {
                Fragments::default()
            },
            terms: if format >= Format::Irb3 {
                Some(input.blob()?)
            } else {
                None
            },
            tail: input,
        })
    }
    pub fn index(&self, bytes: &[u8]) -> Result<RowIndex, Error> {
        let start = |s: &str| {
            u32::try_from(
                s.as_ptr()
                    .addr()
                    .checked_sub(bytes.as_ptr().addr() + 4)
                    .ok_or(Error::Invalid)?,
            )
            .map_err(|_| Error::Limit)
        };
        let mut columns = Vec::with_capacity(self.rows.len());
        for r in &self.rows {
            columns.push([start(r.ns)?, start(r.id)?, start(r.text)?]);
        }
        let last = self.rows.last().ok_or(Error::Invalid)?.text;
        Ok(RowIndex {
            columns: Zeroizing::new(columns.into_boxed_slice()),
            times: start(last)? as usize + 4 + last.len(),
            tail: bytes.len() - self.tail.0.len(),
            format: self.format,
        })
    }
    pub fn mask(&self, terms: &[&str]) -> u64 {
        let mut mask = u64::MAX;
        for t in terms.iter().flat_map(|s| s.as_bytes().windows(3)) {
            if let Ok(i) = self
                .lists
                .binary_search_by_key(&gram(t), |v| usize::from(v.0))
            {
                mask &= self.lists[i].1;
            }
        }
        mask
    }
    pub const fn selected(mask: u64, i: usize) -> bool {
        mask & (1 << (i / PAGE)) != 0
    }
    fn needs(filter: &crate::Filter, k: &str) -> bool {
        use crate::Filter::{
            All, Any, AnyRecord, Contains, Eq, Exists, Missing, Not, Null, Prefix, Range,
        };
        match filter {
            AnyRecord => false,
            All(v) | Any(v) => v.iter().any(|f| Self::needs(f, k)),
            Not(f) => Self::needs(f, k),
            Eq(field, _)
            | Prefix(field, _)
            | Contains(field, _)
            | Null(field)
            | Missing(field)
            | Exists(field)
            | Range(field, _, _) => field == k,
        }
    }
    #[cfg(test)]
    pub fn visit_terms(
        &self,
        mut add: impl FnMut(&str, usize) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if let Some(bytes) = self.terms {
            let mut s = Input(bytes);
            let mut previous = 0u16;
            while !s.0.is_empty() {
                let offset = s.size()?;
                let count = u16::from_le_bytes(s.fixed()?);
                if count == 0 {
                    return Err(Error::Invalid);
                }
                let mut word = None;
                for _ in 0..count {
                    previous = previous.wrapping_add(u16::from_le_bytes(s.fixed()?));
                    let id = usize::from(previous);
                    let row = self.rows.get(id).ok_or(Error::Invalid)?;
                    if word.is_none() {
                        word = row
                            .text
                            .get(offset..)
                            .and_then(|suffix| suffix.split_whitespace().next());
                    }
                    add(word.ok_or(Error::Invalid)?, id)?;
                }
            }
        } else {
            for (i, r) in self.rows.iter().enumerate() {
                for word in r.text.split_whitespace() {
                    add(word, i)?;
                }
            }
        }
        Ok(())
    }
    pub fn records(&self) -> Result<Vec<Record>, Error> {
        if self.lists != postings(self.rows.iter().map(|r| r.text), self.rows.len()) {
            return Err(Error::Invalid);
        }
        if self.ordered
            && (self.fragments.encode()
                != Fragments::select(
                    &self.rows.iter().map(|r| r.text).collect::<Vec<_>>(),
                    self.format >= Format::Irb5,
                )
                .encode())
        {
            return Err(Error::Invalid);
        }
        if let Some(bytes) = self.terms
            && dictionary(self.rows.iter().map(|r| r.text))?.as_slice() != bytes
        {
            return Err(Error::Invalid);
        }
        self.materialise()
    }
    // Immutable blocks have already passed their content identifier check.
    // Full verification additionally regenerates all search accelerators.
    pub fn materialise(&self) -> Result<Vec<Record>, Error> {
        let mut out: Vec<_> = self
            .rows
            .iter()
            .map(|r| {
                let mut v = Record::new(r.ns, r.id, r.text);
                v.time = r.time;
                v
            })
            .collect();
        self.fill_columns(&mut out, Some, Columns::All)?;
        Ok(out)
    }
    // Keep page ordinals separate from compact output positions. Sparse
    // columns are traversed once, regardless of the number of selected rows.
    pub fn materialise_selected(
        &self,
        positions: &[usize],
        columns: Columns<'_>,
    ) -> Result<Vec<Record>, Error> {
        let mut out = Vec::with_capacity(positions.len());
        for &pos in positions {
            let r = self.rows.get(pos).ok_or(Error::Invalid)?;
            let mut v = Record::new(r.ns, r.id, r.text);
            v.time = r.time;
            out.push(v);
        }
        self.fill_columns(&mut out, |pos| positions.binary_search(&pos).ok(), columns)?;
        Ok(out)
    }

    pub fn attributes(
        &self,
        only: Option<usize>,
        columns: Columns<'_>,
    ) -> Result<Vec<Record>, Error> {
        let mut out: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(i, _)| only.is_none_or(|n| n == *i))
            .map(|(_, r)| {
                let mut v = Record::default();
                v.time = r.time;
                v
            })
            .collect();
        self.fill_columns(
            &mut out,
            |pos| only.map_or(Some(pos), |n| (n == pos).then_some(0)),
            columns,
        )?;
        Ok(out)
    }
    // Stream the common vector-only layout. Rich and legacy blocks use the
    // ordinary decoder, keeping absent fields and sparse eligibility identical.
    pub fn column(
        &self,
        field: &str,
        mut visit: impl FnMut(usize, &[f32]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut s = self.tail;
        if self.terms.is_none() || s.size()? != 0 || s.size()? != 0 || s.size()? != 0 {
            for (i, r) in self
                .attributes(None, Columns::Vector(field))?
                .iter()
                .enumerate()
            {
                if let Some(v) = r.vectors.get(field) {
                    visit(i, v)?;
                }
            }
            return Ok(());
        }
        let mut scratch = Zeroizing::new(Vec::new());
        for i in 0..self.rows.len() {
            let n = s.size()?;
            if n > 256 {
                return Err(Error::Limit);
            }
            let mut found = false;
            for _ in 0..n {
                let k = s.text()?;
                let len = s.size()?;
                if !(1..=16384).contains(&len) || k.len() > 256 {
                    return Err(Error::Limit);
                }
                let (raw, rest) = s.0.split_at_checked(len * 4).ok_or(Error::Invalid)?;
                s.0 = rest;
                if k == field {
                    if found {
                        return Err(Error::Invalid);
                    }
                    found = true;
                    scratch.clear();
                    scratch.extend(
                        raw.as_chunks::<4>()
                            .0
                            .iter()
                            .copied()
                            .map(f32::from_le_bytes),
                    );
                    visit(i, &scratch)?;
                }
            }
        }
        if self.format == Format::Irb6 {
            Self::read_blobs(
                self.rows.len(),
                Columns::Vector(field),
                &mut s,
                &mut [],
                |_| None,
            )?;
        }
        if !s.0.is_empty() {
            return Err(Error::Invalid);
        }
        Ok(())
    }
    fn read_blobs(
        count: usize,
        columns: Columns<'_>,
        s: &mut Input<'_>,
        out: &mut [Record],
        index: impl Fn(usize) -> Option<usize>,
    ) -> Result<(), Error> {
        let fields = s.size()?;
        if !(1..=count * 256).contains(&fields) {
            return Err(Error::Invalid);
        }
        let mut sizes = vec![0usize; count];
        let mut last_key = None;
        for _ in 0..fields {
            let key = s.text()?;
            let entries = s.size()?;
            if !(1..=256).contains(&key.len())
                || matches!(key, "time" | "text")
                || last_key.is_some_and(|previous| previous >= key)
                || !(1..=count).contains(&entries)
            {
                return Err(Error::Invalid);
            }
            last_key = Some(key);
            let (keep, copy) = match columns {
                Columns::All => (true, true),
                Columns::Projection(q) => (true, q.select.contains(key)),
                Columns::Candidates(q, _) => (Self::needs(&q.filter, key), false),
                Columns::Vector(_) => (false, false),
            };
            let mut previous = None;
            for _ in 0..entries {
                let i = s.size()?;
                if i >= count || previous.is_some_and(|n| n >= i) {
                    return Err(Error::Invalid);
                }
                previous = Some(i);
                let bytes = s.blob()?;
                sizes[i] += bytes.len();
                if sizes[i] > 1 << 20 {
                    return Err(Error::Limit);
                }
                if let Some(target) = index(i).filter(|_| keep) {
                    let row = out.get_mut(target).ok_or(Error::Invalid)?;
                    if row.present(key) {
                        return Err(Error::Invalid);
                    }
                    if row.blobs.len() >= 256 {
                        return Err(Error::Limit);
                    }
                    // Presence filters and policy checks only need the key.
                    // Selected fields are always loaded from the backing page.
                    row.blobs
                        .insert(key.into(), if copy { bytes.to_vec() } else { Vec::new() });
                }
            }
        }
        Ok(())
    }
    fn read_vectors(
        count: usize,
        needed: impl Fn(&str) -> bool,
        s: &mut Input<'_>,
        out: &mut [Record],
        index: impl Fn(usize) -> Option<usize>,
    ) -> Result<(), Error> {
        for i in 0..count {
            let n = s.size()?;
            if n > 256 {
                return Err(Error::Limit);
            }
            for _ in 0..n {
                let k = s.text()?;
                let len = s.size()?;
                if !(1..=16384).contains(&len) || k.len() > 256 {
                    return Err(Error::Limit);
                }
                let (values, rest) = s.0.split_at_checked(len * 4).ok_or(Error::Invalid)?;
                s.0 = rest;
                let Some(target) = index(i).filter(|_| needed(k)) else {
                    continue;
                };
                let row = out.get_mut(target).ok_or(Error::Invalid)?;
                let v = values
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(f32::from_le_bytes)
                    .collect();
                if row.vectors.insert(k.into(), v).is_some() {
                    return Err(Error::Invalid);
                }
            }
        }
        Ok(())
    }
    // Keep projection-only fields borrowed until the winners are known.
    pub(super) fn candidates(
        &self,
        q: &crate::Request,
        positions: Option<&[usize]>,
        weights: Option<&crate::Weights>,
    ) -> Result<Vec<Record>, Error> {
        let count = positions.map_or(self.rows.len(), <[usize]>::len);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let pos = positions.map_or(i, |p| p[i]);
            let row = self.rows.get(pos).ok_or(Error::Invalid)?;
            let mut r = if weights.is_some() {
                Record::new(row.ns, row.id, row.text)
            } else {
                Record::default()
            };
            r.time = row.time;
            out.push(r);
        }
        self.fill_columns(
            &mut out,
            |i| positions.map_or(Some(i), |p| p.binary_search(&i).ok()),
            Columns::Candidates(q, weights),
        )?;
        Ok(out)
    }
    fn fill_columns(
        &self,
        out: &mut [Record],
        index: impl Fn(usize) -> Option<usize>,
        columns: Columns<'_>,
    ) -> Result<(), Error> {
        Self::decode_columns(self.tail, self.rows.len(), self.format, out, index, columns)
    }
    fn decode_columns(
        mut s: Input<'_>,
        count: usize,
        format: Format,
        out: &mut [Record],
        index: impl Fn(usize) -> Option<usize>,
        columns: Columns<'_>,
    ) -> Result<(), Error> {
        let modern = format >= Format::Irb3;
        for numeric in [false, true] {
            for _ in 0..s.size()? {
                let k = s.text()?;
                if k.len() > 256 {
                    return Err(Error::Limit);
                }
                let keep = columns.needed(k);
                for _ in 0..s.size()? {
                    let i = s.size()?;
                    if i >= count {
                        return Err(Error::Invalid);
                    }
                    let Some(target) = index(i).filter(|_| keep) else {
                        if numeric {
                            s.integer()?;
                        } else {
                            s.text()?;
                        }
                        continue;
                    };
                    let row = out.get_mut(target).ok_or(Error::Invalid)?;
                    let duplicate = if numeric {
                        row.numbers.insert(k.into(), s.integer()?).is_some()
                    } else {
                        row.fields.insert(k.into(), s.text()?.into()).is_some()
                    };
                    if duplicate {
                        return Err(Error::Invalid);
                    }
                }
            }
        }
        let mut prev = None;
        for _ in 0..s.size()? {
            let i = s.size()?;
            if prev.is_some_and(|n| i <= n) {
                return Err(Error::Invalid);
            }
            prev = Some(i);
            if i >= count {
                return Err(Error::Invalid);
            }
            let Some(target) = index(i) else {
                s.blob()?;
                continue;
            };
            let r = out.get_mut(target).ok_or(Error::Invalid)?;
            if modern {
                (r.tags, r.metrics, r.nulls) =
                    serde_json::from_slice(s.blob()?).map_err(|_| Error::Invalid)?;
            } else {
                (r.tags, r.metrics, r.nulls, r.vectors) =
                    serde_json::from_slice(s.blob()?).map_err(|_| Error::Invalid)?;
            }
        }
        if modern {
            Self::read_vectors(count, |k| columns.needed(k), &mut s, out, &index)?;
        }
        if format == Format::Irb6 {
            Self::read_blobs(count, columns, &mut s, out, index)?;
            for row in out {
                row.validate_arrays()?;
            }
        }
        if !s.0.is_empty() {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn candidates_keep_scores_and_nested_filters_without_projected_payloads() {
        let mut r = Record::new("n", "a", "body");
        r.fields.insert("title".into(), "needle".into());
        r.fields.insert("payload".into(), "x".repeat(16384));
        r.numbers.insert("line".into(), 11);
        r.vectors.insert("embedding".into(), vec![0.5; 512]);
        let bytes = encode(&[&r]).expect("encode");
        let page = Page::open(&bytes, 1).expect("page");
        let mut q = crate::Request::literal("needle");
        q.filter = crate::Filter::Not(Box::new(crate::Filter::Any(vec![crate::Filter::Missing(
            "line".into(),
        )])));
        q.select.insert("payload".into());
        let mut w = crate::Weights::default();
        w.fields.insert("title".into(), 2.);
        let rows = page
            .candidates(&q, Some(&[0]), Some(&w))
            .expect("candidates");
        assert_eq!(rows[0].fields["title"], "needle");
        assert_eq!(rows[0].numbers["line"], 11);
        assert!(rows[0].vectors.is_empty());
        assert!(!rows[0].fields.contains_key("payload"));
        let full = page
            .materialise_selected(&[0], Columns::All)
            .expect("winner");
        assert_eq!(full[0].fields["payload"], r.fields["payload"]);
        assert_eq!(full[0].vectors, r.vectors);
    }
    #[test]
    fn irb6_wire_vector_and_irb5_compatibility() -> Result<(), Error> {
        let mut row = Record::new("n", "a", "");
        let mut expected = b"IRB5\x01\0\0\0\x01\0\0\0n\x01\0\0\0a".to_vec();
        // Empty text, timestamp, postings, fragments, dictionary, scalar
        // columns, JSON extensions and vector count.
        expected.extend([0; 40]);
        assert_eq!(encode(&[&row])?.as_slice(), expected);
        row.blobs.insert("b".into(), vec![0, 255, 128]);
        expected[..4].copy_from_slice(b"IRB6");
        expected.extend([
            1, 0, 0, 0, 1, 0, 0, 0, b'b', 1, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 255, 128,
        ]);
        assert_eq!(encode(&[&row])?.as_slice(), expected);
        assert_eq!(Page::open(&expected, 1)?.records()?[0].blobs, row.blobs);
        for len in 0..expected.len() {
            assert!(
                Page::open(&expected[..len], 1)
                    .and_then(|p| p.records())
                    .is_err()
            );
        }
        expected[..4].copy_from_slice(b"IRB5");
        assert!(Page::open(&expected, 1)?.records().is_err());
        Ok(())
    }

    #[test]
    fn irb6_sparse_columns_are_loaded_on_demand() -> Result<(), Error> {
        let mut a = Record::new("n", "a", "first");
        let b = Record::new("n", "b", "second");
        let mut c = Record::new("n", "c", "third");
        a.blobs.insert("payload".into(), vec![]);
        c.blobs.insert("payload".into(), vec![0xfe; 8192]);
        c.blobs.insert("other".into(), vec![0xff; 32]);
        c.vectors.insert("vec".into(), vec![1., 2.]);
        let data = encode(&[&a, &b, &c])?;
        let page = Page::open(&data, 3)?;
        let rows = page.records()?;
        assert_eq!(rows[0].blobs, a.blobs);
        assert!(rows[1].blobs.is_empty());
        assert_eq!(rows[2].blobs, c.blobs);
        let mut visited = vec![];
        page.column("vec", |i, vector| {
            assert_eq!(vector, [1., 2.]);
            visited.push(i);
            Ok(())
        })?;
        assert_eq!(visited, [2]);
        let mut q = crate::Request::literal("third");
        q.select.insert("payload".into());
        assert!(page.candidates(&q, Some(&[2]), None)?[0].blobs.is_empty());
        q.filter = crate::Filter::Exists("payload".into());
        let candidates = page.candidates(&q, None, None)?;
        assert!(q.filter.accepts(&candidates[0]));
        assert!(!q.filter.accepts(&candidates[1]));
        assert!(q.filter.accepts(&candidates[2]));
        assert_eq!(candidates[2].blobs["payload"], Vec::<u8>::new());
        let index = page.index(&data)?;
        let projected = index.selected(&data, 0..3, Some(("n", "c")), Columns::Projection(&q))?;
        assert_eq!(projected.len(), 1);
        assert_eq!(projected[0].blobs["payload"], c.blobs["payload"]);
        assert_eq!(projected[0].blobs["other"], Vec::<u8>::new());
        let attrs = page.attributes(Some(2), Columns::Projection(&q))?;
        assert_eq!(attrs[0].blobs, projected[0].blobs);
        Ok(())
    }

    #[test]
    fn irb6_rejects_invalid_sparse_columns() -> Result<(), Error> {
        let mut a = Record::new("n", "a", "");
        a.fields.insert("x".into(), "text".into());
        let b = Record::new("n", "b", "");
        let mut buf = encode(&[&a, &b])?;
        buf[..4].copy_from_slice(b"IRB6");
        let prefix = buf.len();
        let mut invalid = |fields: &[(&str, &[usize])]| -> Result<(), Error> {
            buf.truncate(prefix);
            put(&mut buf, fields.len())?;
            for (key, rows) in fields {
                string(&mut buf, key)?;
                put(&mut buf, rows.len())?;
                for &i in *rows {
                    put(&mut buf, i)?;
                    put(&mut buf, 0)?;
                }
            }
            assert!(Page::open(&buf, 2)?.records().is_err());
            Ok(())
        };
        invalid(&[])?;
        for key in ["", "text", "time", "x"] {
            invalid(&[(key, &[0])])?;
        }
        for ordinals in [&[][..], &[0, 0], &[1, 0], &[2]] {
            invalid(&[("b", ordinals)])?;
        }
        invalid(&[("b", &[0]), ("b", &[1])])?;
        invalid(&[("b", &[0]), ("a", &[1])])?;
        Ok(())
    }

    #[test]
    fn shared_trigrams_match_full_page_scan() {
        let mut texts = vec!["unrelated"; 257];
        texts[62] = "common λtext";
        texts[63] = "common μtext";
        texts[64] = "common μtext";
        texts[65] = "common μ";
        texts[192] = "common λtext";
        texts[256] = "";
        let mut masks = Map::new();
        for (i, text) in texts.iter().enumerate() {
            for window in text.as_bytes().windows(3) {
                *masks
                    .entry(u16::try_from(gram(window)).expect("slot"))
                    .or_insert(0u64) |= 1 << (i / PAGE);
            }
        }
        let expected = masks
            .into_iter()
            .filter(|(_, m)| m.count_ones() <= 2)
            .collect::<Vec<_>>();
        assert_eq!(postings(texts.iter().copied(), texts.len()), expected);
    }
    #[test]
    fn read_irb3_without_fragment_column() {
        let r = Record::new("ns", "id", "git");
        let mut buf = encode(&[&r]).expect("encode");
        // One row, no page list and no fragment payload.
        let offset = 8 + 3 * 4 + 2 + 2 + 3 + 8 + 4;
        buf.drain(offset..offset + 4);
        buf[..4].copy_from_slice(b"IRB3");
        let page = Page::open(&buf, 1).expect("old block");
        assert!(!page.ordered);
        assert_eq!(page.records().expect("records")[0].text, "git");
    }

    #[test]
    fn legacy_vector_extension() {
        let mut buf = b"IRB2".to_vec();
        put(&mut buf, 1).expect("count");
        for value in ["a", "b", "git"] {
            string(&mut buf, value).expect("column");
        }
        buf.extend(0i64.to_le_bytes());
        for n in [0, 0, 0, 1, 0] {
            put(&mut buf, n).expect("header");
        }
        string(&mut buf, r#"[{},{},[],{"v":[1.0,2.0]}]"#).expect("legacy");
        let page = Page::open(&buf, 1).expect("IRB2");
        let rows = page.records().expect("records");
        assert_eq!(rows[0].vectors["v"], [1., 2.]);
        let mut terms = Vec::new();
        page.visit_terms(|w, i| {
            terms.push((w.to_owned(), i));
            Ok(())
        })
        .expect("terms");
        assert_eq!(terms, [("git".to_owned(), 0)]);
    }
    #[test]
    fn mutations_and_truncations() {
        let mut row = Record::new("ns", "item", "λ git logs");
        row.fields.insert("shell".into(), "zsh".into());
        row.numbers.insert("exit".into(), 0);
        row.vectors.insert("v".into(), vec![1., 2.]);
        row.tags.insert("labels".into(), vec!["one".into()]);
        let original = encode(&[&row]).expect("seed");
        for n in 0..original.len() {
            assert!(
                Page::open(&original[..n], 1)
                    .and_then(|p| p.records())
                    .is_err()
            );
            for bit in 0..8 {
                let mut changed = original.clone();
                changed[n] ^= 1 << bit;
                if let Ok(page) = Page::open(&changed, 1) {
                    let _ = page.attributes(Some(0), Columns::All);
                    let _ = page.records();
                }
            }
        }
    }
}
