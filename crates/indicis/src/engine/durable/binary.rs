//! IRB7 adds adaptive string columns to the IRB5/6 ranked page layout.
//! Numeric and string columns borrow the decompressed buffer during search.
mod compact;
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
    Irb7,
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
fn accelerators(out: &mut Vec<u8>, rows: &[&Record]) -> Result<(), Error> {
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
    Ok(())
}
pub(in crate::engine) use super::super::estimated_size;
pub(super) fn encode(rows: &[&Record]) -> Result<Zeroizing<Vec<u8>>, Error> {
    encode_columns(rows, false)
}
pub(super) fn encode_columns(rows: &[&Record], compact: bool) -> Result<Zeroizing<Vec<u8>>, Error> {
    if rows.is_empty() || rows.len() > ROWS {
        return Err(Error::Limit);
    }
    let mut buf = Zeroizing::new(b"IRB5".to_vec());
    let out = &mut *buf;
    put(out, rows.len())?;
    let compact = compact && rows.len() >= 8;
    let mut remaining = super::LIMIT;
    if compact {
        out[..4].copy_from_slice(b"IRB7");
        put(out, 0)?;
        compact::write_core(out, rows, &mut remaining)?;
    } else {
        for r in rows {
            string(out, &r.namespace)?;
        }
        for r in rows {
            string(out, &r.id)?;
        }
        for r in rows {
            string(out, &r.text)?;
        }
    }
    for r in rows {
        out.extend(r.time.to_le_bytes());
    }
    accelerators(out, rows)?;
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
    if compact {
        put(out, fields.len())?;
        for (key, values) in fields {
            string(out, key)?;
            compact::presence(out, &values, rows.len())?;
            compact::charge(&mut remaining, (key.len() + 8) * values.len())?;
            compact::write(out, &values, &mut remaining, false)?;
        }
    } else {
        sparse_bytes(out, fields)?;
    }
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
    if compact || !blobs.is_empty() {
        if !compact {
            out[..4].copy_from_slice(b"IRB6");
        }
        sparse_bytes(out, blobs)?;
    }
    if compact {
        let expanded = u32::try_from(super::LIMIT - remaining).map_err(|_| Error::Limit)?;
        out[8..12].copy_from_slice(&expanded.to_le_bytes());
    }
    Ok(buf)
}
// Materialising a dictionary can cost much more than retaining its wire page.
// The decoder verifies the declared charge as each reference is resolved.
pub(super) fn materialised_size(bytes: &[u8]) -> Result<usize, Error> {
    let Some(rest) = bytes.strip_prefix(b"IRB7") else {
        return Ok(bytes.len());
    };
    let mut input = Input(rest);
    input.size()?;
    Ok(bytes.len().max(input.expanded()?))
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
    // Check wire order before projection or map insertion can hide a duplicate.
    // Legacy numeric and vector columns were accepted in arbitrary order.
    fn attribute_name(
        &mut self,
        ordered: bool,
        previous: &mut Option<&'a str>,
    ) -> Result<&'a str, Error> {
        let key = self.text()?;
        if ordered {
            if !(1..=256).contains(&key.len())
                || matches!(key, "time" | "text")
                || previous.replace(key).is_some_and(|p| p >= key)
            {
                return Err(Error::Invalid);
            }
        } else if key.len() > 256 {
            return Err(Error::Limit);
        }
        Ok(key)
    }
    fn sparse_row(
        &mut self,
        count: usize,
        ordered: bool,
        previous: &mut Option<usize>,
    ) -> Result<usize, Error> {
        let i = self.size()?;
        if i >= count || (ordered && previous.replace(i).is_some_and(|p| p >= i)) {
            return Err(Error::Invalid);
        }
        Ok(i)
    }
    fn vector(
        &mut self,
        format: Format,
        previous: &mut Option<&'a str>,
    ) -> Result<(&'a str, &'a [u8]), Error> {
        let key = self.attribute_name(format == Format::Irb7, previous)?;
        let len = self.size()?;
        if !(1..=16384).contains(&len) {
            return Err(Error::Limit);
        }
        let (raw, rest) = self.0.split_at_checked(len * 4).ok_or(Error::Invalid)?;
        self.0 = rest;
        Ok((key, raw))
    }
    fn expanded(&mut self) -> Result<usize, Error> {
        let n = self.size()?;
        super::codec::check_size(n)?;
        Ok(n)
    }
    fn core(&mut self, format: Format, count: usize) -> Result<(Vec<Row<'a>>, Strings), Error> {
        let mut rows = Vec::with_capacity(count);
        let mut strings = Strings::default();
        let row = |ns| Row {
            ns,
            id: "",
            text: "",
            time: 0,
        };
        if format == Format::Irb7 {
            strings.remaining = self.expanded()? as u64;
            compact::charge(&mut strings.remaining, 12 * count)?;
            strings.widths[0] = self.values(count, &mut strings.remaining, |_, value| {
                rows.push(row(value));
                Ok(())
            })?;
            strings.widths[1] = self.values(count, &mut strings.remaining, |i, value| {
                rows[i].id = value;
                Ok(())
            })?;
            strings.widths[2] = self.values(count, &mut strings.remaining, |i, value| {
                rows[i].text = value;
                Ok(())
            })?;
        } else {
            for _ in 0..count {
                rows.push(row(self.text()?));
            }
            for r in &mut rows {
                r.id = self.text()?;
            }
            for r in &mut rows {
                r.text = self.text()?;
            }
        }

        Ok((rows, strings))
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
    strings: Strings,
    times: usize,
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

#[derive(Clone, Copy, Default)]
struct Strings {
    widths: [Option<usize>; 3],
    remaining: u64,
}

/// Offsets are valid only for the same complete, verified backing buffer.
pub(super) struct RowIndex {
    columns: Zeroizing<Box<[[u32; 3]]>>,
    times: usize,
    tail: usize,
    format: Format,
    strings: Strings,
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
        let value = |offset: u32, column: usize| {
            let mut s = input(offset as usize)?;
            if self.format == Format::Irb7 {
                s.compact_text(self.strings.widths[column])
            } else {
                s.text()
            }
        };
        for i in candidates {
            let [ns, id, text] = *self.columns.get(i).ok_or(Error::Invalid)?;
            let pair = (value(ns, 0)?, value(id, 1)?);
            if target.is_some_and(|key| pair != key) {
                continue;
            }
            let mut row = Record::new(pair.0, pair.1, value(text, 2)?);
            row.time = input(self.times + i * 8)?.integer()?;
            positions.push(i);
            out.push(row);
        }
        if !out.is_empty() {
            Page::decode_columns(
                input(self.tail)?,
                self.columns.len(),
                self.format,
                self.strings.remaining,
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
            b"IRB7" => Format::Irb7,
            _ => return Err(Error::Invalid),
        };
        let ordered = format >= Format::Irb4;
        let mut input = Input(rest);
        if !(1..=ROWS).contains(&count) || input.size()? != count {
            return Err(Error::Invalid);
        }
        let (mut rows, strings) = input.core(format, count)?;
        // A dictionary's last logical row need not be its last stored value.
        let times = bytes.len() - input.0.len();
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
            strings,
            times,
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
        let start = |s: &str, col: usize| {
            let prefix = if self.format != Format::Irb7 {
                4
            } else if self.strings.widths[col].is_some() {
                0
            } else {
                compact::size(s.len())
            };
            u32::try_from(
                s.as_ptr()
                    .addr()
                    .checked_sub(bytes.as_ptr().addr() + prefix)
                    .ok_or(Error::Invalid)?,
            )
            .map_err(|_| Error::Limit)
        };
        let mut columns = Vec::with_capacity(self.rows.len());
        for r in &self.rows {
            columns.push([start(r.ns, 0)?, start(r.id, 1)?, start(r.text, 2)?]);
        }
        Ok(RowIndex {
            columns: Zeroizing::new(columns.into_boxed_slice()),
            times: self.times,
            strings: self.strings,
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
        if self.strings.remaining != 0 {
            return Err(Error::Invalid);
        }
        let mut scratch = Zeroizing::new(Vec::new());
        for i in 0..self.rows.len() {
            let n = s.size()?;
            if n > 256 {
                return Err(Error::Limit);
            }
            let mut found = false;
            let mut previous = None;
            for _ in 0..n {
                let (k, raw) = s.vector(self.format, &mut previous)?;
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
        if self.format >= Format::Irb6 {
            Self::read_blobs(
                self.format,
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
        format: Format,
        count: usize,
        columns: Columns<'_>,
        s: &mut Input<'_>,
        out: &mut [Record],
        index: impl Fn(usize) -> Option<usize>,
    ) -> Result<(), Error> {
        let fields = s.size()?;
        if format == Format::Irb7 && fields == 0 {
            return Ok(());
        }
        if !(1..=count * 256).contains(&fields) {
            return Err(Error::Invalid);
        }
        let mut sizes = vec![0usize; count];
        let mut last_key = None;
        for _ in 0..fields {
            let key = s.attribute_name(true, &mut last_key)?;
            let entries = s.size()?;
            if !(1..=count).contains(&entries) {
                return Err(Error::Invalid);
            }
            let (keep, copy) = match columns {
                Columns::All => (true, true),
                Columns::Projection(q) => (true, q.select.contains(key)),
                Columns::Candidates(q, _) => (Self::needs(&q.filter, key), false),
                Columns::Vector(_) => (false, false),
            };
            let mut previous = None;
            for _ in 0..entries {
                let i = s.sparse_row(count, true, &mut previous)?;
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
        format: Format,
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
            let mut previous = None;
            for _ in 0..n {
                let (k, values) = s.vector(format, &mut previous)?;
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
        Self::decode_columns(
            self.tail,
            self.rows.len(),
            self.format,
            self.strings.remaining,
            out,
            index,
            columns,
        )
    }
    fn decode_columns(
        mut s: Input<'_>,
        count: usize,
        format: Format,
        remaining: u64,
        out: &mut [Record],
        index: impl Fn(usize) -> Option<usize>,
        columns: Columns<'_>,
    ) -> Result<(), Error> {
        let modern = format >= Format::Irb3;
        for numeric in [false, true] {
            if format == Format::Irb7 && !numeric {
                s.fields(count, remaining, out, &index, columns)?;
                continue;
            }
            let ordered = format == Format::Irb7;
            let mut last_key = None;
            for _ in 0..s.size()? {
                let k = s.attribute_name(ordered, &mut last_key)?;
                let keep = columns.needed(k);
                let mut previous = None;
                for _ in 0..s.size()? {
                    let i = s.sparse_row(count, ordered, &mut previous)?;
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
            let i = s.sparse_row(count, true, &mut prev)?;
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
            Self::read_vectors(format, count, |k| columns.needed(k), &mut s, out, &index)?;
        }
        if format >= Format::Irb6 {
            Self::read_blobs(format, count, columns, &mut s, out, index)?;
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
    fn adaptive_wire_round_trip_and_row_offsets() -> Result<(), Error> {
        let mut rows = Vec::new();
        for i in 0..257 {
            let mut r = Record::new(
                "ns",
                format!("A{i:025}"),
                if i % 2 == 0 {
                    "café repeated"
                } else {
                    "other β"
                },
            );
            r.time = 500 - i;
            if i % 3 != 0 {
                r.fields.insert(
                    "optional".into(),
                    if i % 2 == 0 {
                        String::new()
                    } else {
                        "ok".into()
                    },
                );
            }
            if i == 256 {
                r.blobs.insert("bin".into(), vec![0xff, 0]);
                r.fields.insert("rare".into(), "last".into());
            }
            rows.push(r);
        }
        let refs = rows.iter().collect::<Vec<_>>();
        let legacy = encode(&refs)?;
        let data = encode_columns(&refs, true)?;
        assert_eq!(&data[..4], b"IRB7");
        assert!(data.len() < legacy.len());
        let page = Page::open(&data, rows.len())?;
        let expected = serde_json::to_value(&rows).expect("expected");
        assert_eq!(
            serde_json::to_value(page.records()?).expect("actual"),
            expected
        );
        let index = page.index(&data)?;
        for i in [0, 1, 127, 255, 256] {
            let selected = index.selected(
                &data,
                std::iter::once(i),
                Some(("ns", &rows[i].id)),
                Columns::All,
            )?;
            assert_eq!(
                serde_json::to_value(&selected[0]).expect("selected"),
                expected[i]
            );
        }
        let mut terms = Vec::new();
        page.visit_terms(|s, i| {
            terms.push((i, s.to_owned()));
            Ok(())
        })?;
        assert!(terms.contains(&(256, "café".into())));
        assert!(terms.contains(&(255, "β".into())));
        Ok(())
    }

    #[test]
    fn compact_lengths_and_derived_offsets_are_checked() -> Result<(), Error> {
        let rows: Vec<_> = (0..16)
            .map(|i| {
                let mut r = Record::new("a", format!("{i:03}"), "αβ");
                if i % 2 == 0 {
                    r.fields.insert("key".to_owned(), "some".repeat(100));
                }
                r
            })
            .collect();
        let refs: Vec<_> = rows.iter().collect();
        let mut bytes = encode_columns(&refs, true)?;
        let page = Page::open(&bytes, rows.len())?;
        assert!(materialised_size(&bytes)? > bytes.len());
        let dict = page.terms.expect("dictionary");
        let at = dict.as_ptr().addr() - bytes.as_ptr().addr();
        for n in 0..bytes.len() {
            assert!(
                Page::open(&bytes[..n], rows.len())
                    .and_then(|p| p.records())
                    .is_err(),
                "{n}"
            );
        }
        let expanded = u32::try_from(materialised_size(&bytes)?).expect("size");
        for n in [0, expanded - 1, expanded + 1, u32::MAX] {
            bytes[8..12].copy_from_slice(&n.to_le_bytes());
            assert!(
                Page::open(&bytes, rows.len())
                    .and_then(|p| p.records())
                    .is_err()
            );
        }
        bytes[8..12].copy_from_slice(&expanded.to_le_bytes());
        bytes[at] = 1;
        let broken = Page::open(&bytes, rows.len())?;
        assert!(broken.visit_terms(|_, _| Ok(())).is_err());
        assert!(broken.records().is_err());
        Ok(())
    }

    #[test]
    fn irb7_checks_wire_order_even_for_unselected_columns() -> Result<(), Error> {
        let rows: Vec<_> = (0..8)
            .map(|i| Record::new("n", i.to_string(), ""))
            .collect();
        let refs: Vec<_> = rows.iter().collect();
        for compact in [false, true] {
            let mut data = encode_columns(&refs, compact)?;
            let prefix = data.len() - Page::open(&data, rows.len())?.tail.0.len();
            let mut check = |numbers: &[(&str, &[usize])],
                             vectors: &[&str],
                             ordered: bool|
             -> Result<(), Error> {
                data.truncate(prefix);
                put(&mut data, 0)?;
                put(&mut data, numbers.len())?;
                for &(key, entries) in numbers {
                    string(&mut data, key)?;
                    put(&mut data, entries.len())?;
                    for &i in entries {
                        put(&mut data, i)?;
                        data.extend(1_i64.to_le_bytes());
                    }
                }
                put(&mut data, 0)?;
                for i in 0..rows.len() {
                    let keys = if i == 0 { vectors } else { &[] };
                    put(&mut data, keys.len())?;
                    for key in keys {
                        string(&mut data, key)?;
                        put(&mut data, 1)?;
                        data.extend(1_f32.to_le_bytes());
                    }
                }
                if compact {
                    put(&mut data, 0)?;
                }
                let page = Page::open(&data, rows.len())?;
                let expected = if compact && !ordered {
                    Err(Error::Invalid)
                } else {
                    Ok(())
                };
                assert_eq!(page.records().map(drop), expected);
                assert_eq!(page.column("unused", |_, _| Ok(())), expected);
                Ok(())
            };
            check(&[("a", &[0, 1]), ("b", &[1])], &["c", "d"], true)?;
            check(&[("a", &[1, 0])], &[], false)?;
            check(&[("b", &[0]), ("a", &[1])], &[], false)?;
            check(&[("a", &[0]), ("a", &[1])], &[], false)?;
            check(&[], &["d", "c"], false)?;
        }
        Ok(())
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
