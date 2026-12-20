//! Stream a chronological base in independently compressed text and attribute pages.
use super::super::{Filter, Key, Request, Segments, Selected, validate};
use super::{
    Buffer, DELETED, Error, MAX_ROWS, Read, Record, Segment, Write, Zeroizing, blob, decode_block,
    number, put, read_block, read_directory, slot, take, write_block,
};
use std::{cmp::Reverse, collections::HashSet};
use zeroize::Zeroize;

const MAGIC: &[u8; 8] = b"INDP\x01\0\0\0";
const PAGE_ROWS: usize = 1024;
const PAGE_BYTES: usize = 1 << 20;
const MAX_SEEN: usize = 32 << 20;
impl Segment {
    /// Write a compacted base in time order. A base has no older layer to mask.
    /// # Errors
    /// Returns an error on I/O failure or oversized fields. Never use for a delta.
    pub fn write_paged(&self, mut out: impl Write) -> Result<(), Error> {
        out.write_all(MAGIC).map_err(|_| Error::Unavailable)?;
        let mut grams: Vec<_> = self.grams.keys().copied().collect();
        grams.sort_unstable();
        write_block(&mut out, 0, grams.as_flattened())?;
        let count = self.rows.iter().filter(|r| r.text != DELETED).count();
        write_block(&mut out, 4, &slot(count)?.to_le_bytes())?;
        let mut texts = Buffer::default();
        let mut attrs = Buffer::default();
        let mut n = 0;
        for r in self.rows.iter().filter(|r| r.text != DELETED) {
            put(&mut texts, self.texts.get(r.text).as_bytes())?;
            attrs.extend(r.time.to_le_bytes());
            put(&mut attrs, self.names.get(r.ns).as_bytes())?;
            put(&mut attrs, r.id.get(&self.ids).as_bytes())?;
            if let Some(extra) = &r.extra {
                let payload =
                    Zeroizing::new(serde_json::to_vec(extra).map_err(|_| Error::Invalid)?);
                put(&mut attrs, &payload)?;
            } else {
                put(&mut attrs, &[])?;
            }
            n += 1;
            if n == PAGE_ROWS || texts.len() + attrs.len() >= PAGE_BYTES {
                write_block(&mut out, 5, &texts)?;
                write_block(&mut out, 6, &attrs)?;
                texts.zeroize();
                attrs.zeroize();
                n = 0;
            }
        }
        if n != 0 {
            write_block(&mut out, 5, &texts)?;
            write_block(&mut out, 6, &attrs)?;
        }
        Ok(())
    }
    /// Test the directory before loading the base or its deltas.
    /// # Errors
    /// Rejects malformed headers and unsupported requests.
    pub fn paged_might_match(mut input: impl Read, q: &Request) -> Result<bool, Error> {
        validate(q)?;
        Ok(Self::directory_matches(
            &read_directory(&mut input, *MAGIC)?,
            q,
        ))
    }
    /// Fully validate and reconstitute a paged base for maintenance.
    /// # Errors
    /// Rejects corrupt frames, duplicate keys, inconsistent ordering and trailing bytes.
    pub fn read_paged(mut input: impl Read) -> Result<Self, Error> {
        let directory = read_directory(&mut input, *MAGIC)?;
        let count = row_count(&mut input)?;
        let mut remaining = count;
        let mut records = Vec::new().into_iter();
        let mut failure = None;
        let mut previous = None;
        let rows = std::iter::from_fn(|| {
            loop {
                if let Some(row) = records.next() {
                    return Some(row);
                }
                if remaining == 0 {
                    return None;
                }
                match full_page(&mut input, &mut remaining, &mut previous) {
                    Ok(page) => records = page.into_iter(),
                    Err(e) => {
                        failure = Some(e);
                        return None;
                    }
                }
            }
        });
        let seg = Self::build(rows, [])?;
        if let Some(e) = failure {
            return Err(e);
        }
        if seg.rows.len() != count
            || directory.len() / 3 != seg.grams.len()
            || directory
                .chunks_exact(3)
                .any(|g| !seg.grams.contains_key(g))
            || input.read(&mut [0]).map_err(|_| Error::Unavailable)? != 0
        {
            return Err(Error::Invalid);
        }
        Ok(seg)
    }
}
fn row_count(input: &mut impl Read) -> Result<usize, Error> {
    let raw = read_block(input, 4)?;
    if raw.len() != 4 {
        return Err(Error::Invalid);
    }
    let count = number(&mut raw.as_slice())? as usize;
    if count > MAX_ROWS {
        return Err(Error::Limit);
    }
    Ok(count)
}
fn utf8<'a>(s: &mut &'a [u8]) -> Result<&'a str, Error> {
    std::str::from_utf8(blob(s)?).map_err(|_| Error::Invalid)
}
struct Fields<'a> {
    time: i64,
    ns: &'a str,
    id: &'a str,
    extra: &'a [u8],
}
impl<'a> Fields<'a> {
    fn read(data: &mut &'a [u8]) -> Result<Self, Error> {
        let time = i64::from_le_bytes(take(data, 8)?.try_into().map_err(|_| Error::Invalid)?);
        let ns = utf8(data)?;
        let id = utf8(data)?;
        let extra = blob(data)?;
        if ns.is_empty() || ns.len() > 256 || id.is_empty() || id.len() > 1024 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            time,
            ns,
            id,
            extra,
        })
    }
    fn record(&self, text: &str) -> Result<Record, Error> {
        let mut r = if self.extra.is_empty() {
            Record::default()
        } else {
            let value: Record = serde_json::from_slice(self.extra).map_err(|_| Error::Invalid)?;
            if !value.id.is_empty()
                || !value.namespace.is_empty()
                || !value.text.is_empty()
                || value.time != self.time
            {
                return Err(Error::Invalid);
            }
            value
        };
        r.time = self.time;
        r.id.push_str(self.id);
        r.namespace.push_str(self.ns);
        r.text.push_str(text);
        r.validate()?;
        Ok(r)
    }
}
type Position = (Reverse<i64>, String, String);
fn full_page(
    input: &mut impl Read,
    remaining: &mut usize,
    previous: &mut Option<Position>,
) -> Result<Vec<Record>, Error> {
    let texts = read_block(input, 5)?;
    let attrs = read_block(input, 6)?;
    let mut text = texts.as_slice();
    let mut meta = attrs.as_slice();
    let mut rows = Vec::new();
    while !text.is_empty() {
        if rows.len() >= PAGE_ROWS || *remaining == 0 {
            return Err(Error::Invalid);
        }
        let field = Fields::read(&mut meta)?;
        let pos = (
            Reverse(field.time),
            field.ns.to_owned(),
            field.id.to_owned(),
        );
        if previous.as_ref().is_some_and(|p| p >= &pos) {
            return Err(Error::Invalid);
        }
        *previous = Some(pos);
        rows.push(field.record(utf8(&mut text)?)?);
        *remaining -= 1;
    }
    if rows.is_empty() || !meta.is_empty() {
        return Err(Error::Invalid);
    }
    Ok(rows)
}

#[derive(Default)]
struct Page {
    keys: Vec<Key>,
    seen: HashSet<String>,
    bytes: usize,
    skip: usize,
}
impl Drop for Page {
    fn drop(&mut self) {
        for mut t in self.seen.drain() {
            t.zeroize();
        }
    }
}
impl Page {
    fn push(&mut self, q: &Request, item: &Selected<'_>) -> Result<bool, Error> {
        if q.distinct {
            if self.seen.contains(item.text) {
                return Ok(false);
            }
            self.bytes += item.text.len() + 32;
            if self.bytes > MAX_SEEN {
                return Err(Error::Limit);
            }
            self.seen.insert(item.text.into());
        }
        if self.skip != 0 {
            self.skip -= 1;
        } else {
            self.keys.push(Key {
                namespace: item.ns.into(),
                id: item.id.into(),
            });
        }
        Ok(self.keys.len() >= q.limit)
    }
}
const fn position<'a>(r: &Selected<'a>) -> (Reverse<i64>, &'a str, &'a str) {
    (Reverse(r.time), r.ns, r.id)
}
impl Segments {
    /// Merge these newer deltas with an immutable paged base. Reads one page at a time.
    /// # Errors
    /// Rejects invalid inputs, cancellation, stale views and excessive deduplication state.
    /// Only accessed blocks are checked. Use full validation before trusting a new store.
    pub fn recent_paged(
        &self,
        mut input: impl Read,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<Key>, Error> {
        validate(q)?;
        let stop = || cancel() || !self.current(self.generation);
        if stop() {
            return Err(Error::Cancelled);
        }
        if q.limit == 0 {
            return Ok(Vec::new());
        }
        let mut page = Page::default();
        page.skip = q.offset;
        let mut delta = self
            .selected(q, &allow, &cancel, 0, q.limit.saturating_add(q.offset))?
            .into_iter()
            .peekable();
        let terms: Vec<_> = q.text.split_whitespace().collect();
        let needle = terms
            .iter()
            .max_by_key(|s| s.len())
            .copied()
            .unwrap_or_default();
        let finder = memchr::memmem::Finder::new(needle);
        let directory = read_directory(&mut input, *MAGIC)?;
        if Segment::directory_matches(&directory, q) {
            let mut remaining = row_count(&mut input)?;
            'pages: while remaining > 0 {
                if stop() {
                    return Err(Error::Cancelled);
                }
                let texts = read_block(&mut input, 5)?;
                let matches = candidates(&texts, &finder, &mut remaining)?;
                let attrs = decode_block(&mut input, 6, !matches.is_empty())?;
                let mut meta = attrs.as_slice();
                let mut next = 0;
                for (index, text) in matches {
                    if stop() {
                        return Err(Error::Cancelled);
                    }
                    while next < index {
                        Fields::read(&mut meta)?;
                        next += 1;
                    }
                    let field = Fields::read(&mut meta)?;
                    next += 1;
                    if q.namespaces.as_ref().is_some_and(|s| !s.contains(field.ns))
                        || self.shadows(field.ns, field.id)
                        || !allow(field.ns, field.id)
                    {
                        continue;
                    }
                    if !terms.iter().all(|term| text.contains(term)) {
                        continue;
                    }
                    if !matches!(q.filter, Filter::AnyRecord)
                        && !q.filter.accepts(&field.record(text)?)
                    {
                        continue;
                    }
                    let item = Selected {
                        time: field.time,
                        ns: field.ns,
                        id: field.id,
                        text,
                    };
                    while let Some(hit) = delta.next_if(|d| position(d) < position(&item)) {
                        if page.push(q, &hit)? {
                            break 'pages;
                        }
                    }
                    if page.push(q, &item)? {
                        break 'pages;
                    }
                }
            }
        }
        if page.keys.len() < q.limit {
            for hit in delta {
                if page.push(q, &hit)? {
                    break;
                }
            }
        }
        if stop() {
            return Err(Error::Cancelled);
        }
        Ok(std::mem::take(&mut page.keys))
    }
}

fn candidates<'a>(
    texts: &'a [u8],
    finder: &memchr::memmem::Finder<'_>,
    remaining: &mut usize,
) -> Result<Vec<(usize, &'a str)>, Error> {
    let mut data = texts;
    let mut matches = Vec::new();
    let possible = finder.find(texts).is_some();
    let mut count = 0;
    while !data.is_empty() {
        if *remaining == 0 || count >= PAGE_ROWS {
            return Err(Error::Invalid);
        }
        let text = utf8(&mut data)?;
        if text.len() > PAGE_BYTES {
            return Err(Error::Limit);
        }
        if possible && finder.find(text.as_bytes()).is_some() {
            matches.push((count, text));
        }
        count += 1;
        *remaining -= 1;
    }
    if count == 0 {
        return Err(Error::Invalid);
    }
    Ok(matches)
}
