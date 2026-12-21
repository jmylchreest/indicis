//! Stream a chronological base in independently compressed text and attribute pages.
use super::super::{Filter, Key, Request, Segments, Selected, validate};
use super::{
    Buffer, DELETED, Error, MAX_ROWS, Read, Record, Segment, Write, Zeroizing, blob, decode_block,
    directory_body, number, put, read_block, slot, take, write_block,
};
use std::io::{Seek, SeekFrom};
use std::{
    cmp::Reverse,
    collections::{HashSet, VecDeque},
};
use zeroize::Zeroize;

const LEGACY: &[u8; 8] = b"INDP\x01\0\0\0";
const FILTERED: &[u8; 8] = b"INDP\x02\0\0\0";
const SEEKABLE: &[u8; 8] = b"INDP\x03\0\0\0";
const MAGIC: &[u8; 8] = b"INDP\x04\0\0\0";
const FIRST_ROWS: usize = 128;
const PAGE_ROWS: usize = 1024;
const PAGE_BYTES: usize = 1 << 20;
const MAX_SEEN: usize = 32 << 20;
// Four-byte windows work across token boundaries and within UTF-8. A
// collision only forces an extra page read. Keep decimal windows disjoint
// from punctuation and words so sequential IDs compress into runs.
const MASK_BYTES: usize = 2048;
fn bit(w: &[u8]) -> (usize, u8) {
    let index = if w.iter().all(u8::is_ascii_digit) {
        w.iter().fold(0, |n, b| n * 10 + usize::from(b - b'0'))
    } else {
        10000 + w.iter().fold(0_usize, |n, &b| n * 11 + usize::from(b)) % (MASK_BYTES * 8 - 10000)
    };
    (index / 8, 1 << (index % 8))
}

fn summary(mut texts: &[u8]) -> Result<Buffer, Error> {
    let mut mask = Zeroizing::new(vec![0; MASK_BYTES]);
    let mut count = 0;
    while !texts.is_empty() {
        if count >= PAGE_ROWS {
            return Err(Error::Invalid);
        }
        for w in blob(&mut texts)?.windows(4) {
            let (i, flag) = bit(w);
            mask[i] |= flag;
        }
        count += 1;
    }
    mask.extend(slot(count)?.to_le_bytes());
    Ok(mask)
}

const GROUP_SIZE: usize = 16;
const ENTRY: usize = MASK_BYTES + 8;

#[derive(Default)]
struct Group {
    index: Buffer,
    body: Buffer,
}
impl Group {
    fn add(&mut self, out: &mut impl Write, texts: &[u8], attrs: &[u8]) -> Result<(), Error> {
        let start = self.body.len();
        write_block(&mut *self.body, 5, texts)?;
        write_block(&mut *self.body, 6, attrs)?;
        self.index.extend_from_slice(&summary(texts)?);
        self.index
            .extend(slot(self.body.len() - start)?.to_le_bytes());
        if self.index.len() == GROUP_SIZE * ENTRY || self.body.len() >= PAGE_BYTES {
            self.flush(out)?;
        }
        Ok(())
    }

    fn flush(&mut self, out: &mut impl Write) -> Result<(), Error> {
        if !self.index.is_empty() {
            write_block(out, 8, &self.index)?;
            out.write_all(&self.body).map_err(|_| Error::Unavailable)?;
            self.index.zeroize();
            self.body.zeroize();
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Version {
    Plain,
    Filtered,
    Seekable,
    Grouped,
}

fn preamble(input: &mut impl Read) -> Result<(Version, Option<i64>), Error> {
    let mut magic = [0; 8];
    input.read_exact(&mut magic).map_err(|_| Error::Invalid)?;
    let version = match &magic {
        LEGACY => Version::Plain,
        FILTERED => Version::Filtered,
        SEEKABLE => Version::Seekable,
        MAGIC => Version::Grouped,
        _ => return Err(Error::Invalid),
    };
    if version != Version::Grouped {
        return Ok((version, None));
    }
    let mut time = [0; 8];
    let mut checksum = [0; 4];
    input
        .read_exact(&mut time)
        .and_then(|()| input.read_exact(&mut checksum))
        .map_err(|_| Error::Invalid)?;
    if crc32fast::hash(&time).to_le_bytes() != checksum {
        return Err(Error::Invalid);
    }
    Ok((version, Some(i64::from_le_bytes(time))))
}

struct Header {
    mask: Buffer,
    count: Option<usize>,
    span: Option<u32>,
}

impl Header {
    fn read(input: &mut impl Read, version: Version, remaining: usize) -> Result<Self, Error> {
        if version == Version::Plain {
            return Ok(Self {
                mask: Buffer::default(),
                count: None,
                span: None,
            });
        }
        Self::parse(read_block(input, 7)?, version, remaining)
    }

    fn parse(mut mask: Buffer, version: Version, remaining: usize) -> Result<Self, Error> {
        let mut tail = mask.get(MASK_BYTES..).ok_or(Error::Invalid)?;
        let count = number(&mut tail)? as usize;
        if count == 0 || count > PAGE_ROWS || count > remaining {
            return Err(Error::Invalid);
        }
        let span = if version == Version::Seekable {
            let n = number(&mut tail)?;
            if !(26..=2 * super::MAX + 26).contains(&(n as usize)) {
                return Err(Error::Invalid);
            }
            Some(n)
        } else {
            None
        };
        if !tail.is_empty() {
            return Err(Error::Invalid);
        }
        mask.truncate(MASK_BYTES + 4);
        Ok(Self {
            mask,
            count: Some(count),
            span,
        })
    }

    fn payload<'a, R: Read>(&self, input: &'a mut R) -> std::io::Take<&'a mut R> {
        input.take(self.span.map_or(u64::MAX, u64::from))
    }

    fn finish<R>(&self, input: &std::io::Take<R>) -> Result<(), Error> {
        if self.span.is_some() && input.limit() != 0 {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

#[derive(Default)]
struct Directory(VecDeque<Header>);

impl Directory {
    fn next(
        &mut self,
        input: &mut impl Read,
        version: Version,
        remaining: usize,
    ) -> Result<Header, Error> {
        if version != Version::Grouped {
            return Header::read(input, version, remaining);
        }
        if self.0.is_empty() {
            let raw = super::bounded_block(input, 8, GROUP_SIZE * ENTRY)?;
            let (entries, remainder) = raw.as_chunks::<ENTRY>();
            if entries.is_empty() || !remainder.is_empty() {
                return Err(Error::Invalid);
            }
            let mut left = remaining;
            for entry in entries {
                let header =
                    Header::parse(Zeroizing::new(entry.to_vec()), Version::Seekable, left)?;
                left -= header.count.ok_or(Error::Invalid)?;
                self.0.push_back(header);
            }
        }
        self.0.pop_front().ok_or(Error::Invalid)
    }
}

impl Segment {
    fn latest_live(&self) -> i64 {
        self.rows
            .iter()
            .find(|r| r.text != DELETED)
            .map_or(i64::MIN, |r| r.time)
    }

    /// Write a compacted base in time order. A base has no older layer to mask.
    /// # Errors
    /// Returns an error on I/O failure or oversized fields. Never use for a delta.
    pub fn write_paged(&self, mut out: impl Write) -> Result<(), Error> {
        let time = self.latest_live().to_le_bytes();
        out.write_all(MAGIC)
            .and_then(|()| out.write_all(&time))
            .and_then(|()| out.write_all(&crc32fast::hash(&time).to_le_bytes()))
            .map_err(|_| Error::Unavailable)?;
        let mut grams = Zeroizing::new(self.grams.keys().copied().collect::<Vec<_>>());
        grams.sort_unstable();
        write_block(&mut out, 0, grams.as_flattened())?;
        let count = self.rows.iter().filter(|r| r.text != DELETED).count();
        write_block(&mut out, 4, &slot(count)?.to_le_bytes())?;
        let mut texts = Buffer::default();
        let mut attrs = Buffer::default();
        let mut n = 0;
        let mut group = Group::default();
        let mut capacity = FIRST_ROWS;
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
            if n == capacity || texts.len() + attrs.len() >= PAGE_BYTES {
                group.add(&mut out, &texts, &attrs)?;
                // Keep the first hit independent of the next sixteen pages.
                if capacity == FIRST_ROWS {
                    group.flush(&mut out)?;
                }
                capacity = PAGE_ROWS;
                texts.zeroize();
                attrs.zeroize();
                n = 0;
            }
        }
        if n != 0 {
            group.add(&mut out, &texts, &attrs)?;
        }
        group.flush(&mut out)
    }
    /// Test the directory before loading the base or its deltas.
    /// # Errors
    /// Rejects malformed headers and unsupported requests.
    pub fn paged_might_match(mut input: impl Read, q: &Request) -> Result<bool, Error> {
        validate(q)?;
        preamble(&mut input)?;
        Ok(Self::directory_matches(&directory_body(&mut input)?, q))
    }
    /// Fully validate and reconstitute a paged base for maintenance.
    /// # Errors
    /// Rejects corrupt frames, duplicate keys, inconsistent ordering and trailing bytes.
    pub fn read_paged(mut input: impl Read) -> Result<Self, Error> {
        let (version, newest) = preamble(&mut input)?;
        let directory = directory_body(&mut input)?;
        let count = row_count(&mut input)?;
        let mut remaining = count;
        let mut records = Vec::new().into_iter();
        let mut groups = Directory::default();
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
                match groups
                    .next(&mut input, version, remaining)
                    .and_then(|header| {
                        full_page(&mut input, &mut remaining, &mut previous, &header)
                    }) {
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
        if newest.is_some_and(|time| time != seg.latest_live())
            || seg.rows.len() != count
            || directory.len() / 3 != seg.grams.len()
            || directory
                .as_chunks::<3>()
                .0
                .iter()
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
    header: &Header,
) -> Result<Vec<Record>, Error> {
    let mut payload = header.payload(input);
    let texts = read_block(&mut payload, 5)?;
    if header.count.is_some() && header.mask != summary(&texts)? {
        return Err(Error::Invalid);
    }
    let attrs = read_block(&mut payload, 6)?;
    header.finish(&payload)?;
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
trait Collector {
    fn cutoff(&self, _q: &Request) -> Option<i64> {
        None
    }
    fn push(&mut self, q: &Request, item: &Selected<'_>) -> Result<bool, Error>;
}

impl Collector for Page {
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
fn jump(reader: &mut impl Seek, span: u32) -> Result<bool, Error> {
    reader
        .seek(SeekFrom::Current(i64::from(span)))
        .map_err(|_| Error::Unavailable)?;
    Ok(true)
}

// Keep only the best offset + limit entries across all visited partitions.
// Each partition is itself ordered, so reaching the cutoff ends that scan.
#[derive(Default)]
struct Winners {
    rows: std::collections::BTreeMap<Position, Zeroizing<String>>,
    distinct: std::collections::HashMap<String, Position>,
    bytes: usize,
}
impl Drop for Winners {
    fn drop(&mut self) {
        for (mut text, _) in self.distinct.drain() {
            text.zeroize();
        }
    }
}
impl Collector for Winners {
    fn cutoff(&self, q: &Request) -> Option<i64> {
        if self.rows.len() < q.offset.saturating_add(q.limit) {
            return None;
        }
        self.rows
            .last_key_value()
            .map(|((Reverse(time), _, _), _)| *time)
    }

    fn push(&mut self, q: &Request, item: &Selected<'_>) -> Result<bool, Error> {
        let capacity = q.offset.saturating_add(q.limit);
        let rank = position(item);
        if self.rows.len() == capacity
            && self
                .rows
                .last_key_value()
                .is_some_and(|(p, _)| rank >= (p.0, p.1.as_str(), p.2.as_str()))
        {
            return Ok(true);
        }
        let key = (rank.0, rank.1.to_owned(), rank.2.to_owned());
        if q.distinct {
            if let Some(previous) = self.distinct.get_mut(item.text) {
                if *previous <= key {
                    return Ok(false);
                }
                self.rows.remove(previous);
                previous.clone_from(&key);
            } else {
                self.bytes += 2 * item.text.len() + 32;
                self.distinct.insert(item.text.to_owned(), key.clone());
            }
        }
        self.rows.insert(
            key,
            Zeroizing::new(if q.distinct {
                item.text.to_owned()
            } else {
                String::new()
            }),
        );
        if self.rows.len() > capacity {
            let (_, removed) = self.rows.pop_last().ok_or(Error::Invalid)?;
            if let Some((mut text, _)) = self.distinct.remove_entry(removed.as_str()) {
                self.bytes -= 2 * text.len() + 32;
                text.zeroize();
            }
        }
        if self.bytes > MAX_SEEN {
            return Err(Error::Limit);
        }
        Ok(false)
    }
}

impl Segments {
    /// Merge these newer deltas with an immutable paged base. Reads one page at a time.
    /// # Errors
    /// Rejects invalid inputs, cancellation, stale views and excessive deduplication state.
    /// Only accessed blocks are checked. Use full validation before trusting a new store.
    pub fn recent_paged(
        &self,
        input: impl Read,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<Key>, Error> {
        self.search_pages(input, q, allow, cancel, |_, _| Ok(false))
    }

    /// Search a trusted immutable base, seeking over excluded v3 and v4 pages.
    /// Unread payloads are not checksummed. Fully validate imported bases first.
    /// Older formats use the streaming path.
    /// # Errors
    /// Returns the same errors as `recent_paged`, plus seek failures.
    pub fn recent_seekable(
        &self,
        input: impl Read + Seek,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<Key>, Error> {
        self.search_pages(input, q, allow, cancel, jump)
    }

    /// Merge independent, authorised partitions. Each key and all its updates
    /// must belong to one partition. Event times can overlap. Order is global.
    /// # Errors
    /// Rejects invalid or unavailable inputs, excessive offsets, more than 256
    /// partitions, cancellation and stale views without returning partial results.
    pub fn recent_many<'a, R: Read + Seek>(
        inputs: impl IntoIterator<Item = (&'a Self, R)>,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<Key>, Error> {
        validate(q)?;
        if q.offset.saturating_add(q.limit) > 10000 {
            return Err(Error::Limit);
        }
        let mut winners = Winners::default();
        let mut views = Vec::new();
        for (view, reader) in inputs {
            if views.len() == 256 {
                return Err(Error::Limit);
            }
            views.push(view);
            view.scan_pages(reader, q, &allow, &cancel, jump, &mut winners)?;
        }
        if cancel() || views.iter().any(|v| !v.current(v.generation)) {
            return Err(Error::Cancelled);
        }
        Ok(std::mem::take(&mut winners.rows)
            .into_keys()
            .skip(q.offset)
            .map(|(_, namespace, id)| Key { namespace, id })
            .collect())
    }

    fn search_pages<R: Read>(
        &self,
        input: R,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
        seek: impl Fn(&mut R, u32) -> Result<bool, Error>,
    ) -> Result<Vec<Key>, Error> {
        let mut page = Page::default();
        page.skip = q.offset;
        self.scan_pages(input, q, allow, cancel, seek, &mut page)?;
        Ok(std::mem::take(&mut page.keys))
    }

    fn scan_pages<R: Read>(
        &self,
        mut input: R,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
        seek: impl Fn(&mut R, u32) -> Result<bool, Error>,
        output: &mut impl Collector,
    ) -> Result<(), Error> {
        validate(q)?;
        let stop = || cancel() || !self.current(self.generation);
        let check = || {
            if stop() {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        check()?;
        if q.limit == 0 {
            return Ok(());
        }

        let mut delta = if self.layers.is_empty() {
            Vec::new()
        } else {
            self.selected(q, &allow, &cancel, 0, q.limit.saturating_add(q.offset))?
        }
        .into_iter()
        .peekable();
        let (version, newest) = preamble(&mut input)?;
        // The bound applies only to the base. Deltas can have newer events.
        if newest
            .zip(output.cutoff(q))
            .is_none_or(|(time, floor)| time >= floor)
            && Segment::directory_matches(&directory_body(&mut input)?, q)
        {
            let terms: Vec<_> = q.text.split_whitespace().collect();
            let needle = terms
                .iter()
                .max_by_key(|s| s.len())
                .copied()
                .unwrap_or_default();
            let finder = memchr::memmem::Finder::new(needle);
            let probes = Zeroizing::new(
                terms
                    .iter()
                    .flat_map(|t| t.as_bytes().windows(4))
                    .map(bit)
                    .collect::<Vec<_>>(),
            );
            let mut remaining = row_count(&mut input)?;
            let mut groups = Directory::default();
            while remaining > 0 {
                check()?;
                let header = groups.next(&mut input, version, remaining)?;
                if header.skip(&mut input, &probes, &mut remaining, &seek, &mut groups)? {
                    continue;
                }
                let mut payload = header.payload(&mut input);
                let texts = read_block(&mut payload, 5)?;
                let matches = candidates(&texts, &finder, &terms, &mut remaining, header.count)?;
                let attrs = decode_block(&mut payload, 6, !matches.is_empty())?;
                header.finish(&payload)?;
                let mut meta = attrs.as_slice();
                let mut next = 0;
                for (index, text) in matches {
                    check()?;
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
                        if output.push(q, &hit)? {
                            return check();
                        }
                    }
                    if output.push(q, &item)? {
                        return check();
                    }
                }
            }
        }
        for hit in delta {
            check()?;
            if output.push(q, &hit)? {
                break;
            }
        }
        check()
    }
}

impl Header {
    fn skip<R: Read>(
        &self,
        input: &mut R,
        probes: &[(usize, u8)],
        remaining: &mut usize,
        seek: &impl Fn(&mut R, u32) -> Result<bool, Error>,
        groups: &mut Directory,
    ) -> Result<bool, Error> {
        let Some(count) = self.count else {
            return Ok(false);
        };
        let excluded = |header: &Self| {
            probes
                .iter()
                .rev()
                .any(|&(i, flag)| header.mask[i] & flag == 0)
        };
        if !excluded(self) {
            return Ok(false);
        }
        *remaining -= count;
        // Coalesce consecutive rejected runs, always reading the final page
        // because seeking beyond EOF can succeed on a truncated store.
        if let Some(mut span) = self.span {
            let mut left = *remaining;
            let mut skipped = 0;
            for next in &groups.0 {
                let rows = next.count.ok_or(Error::Invalid)?;
                if left <= rows || !excluded(next) {
                    break;
                }
                span = span
                    .checked_add(next.span.ok_or(Error::Invalid)?)
                    .ok_or(Error::Limit)?;
                left -= rows;
                skipped += 1;
            }
            if left != 0 && seek(input, span)? {
                groups.0.drain(..skipped);
                *remaining = left;
                return Ok(true);
            }
        }
        let mut payload = self.payload(input);
        decode_block(&mut payload, 5, false)?;
        decode_block(&mut payload, 6, false)?;
        self.finish(&payload)?;
        Ok(true)
    }
}

fn candidates<'a>(
    texts: &'a [u8],
    finder: &memchr::memmem::Finder<'_>,
    terms: &[&str],
    remaining: &mut usize,
    declared: Option<usize>,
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
        if possible
            && finder.find(text.as_bytes()).is_some()
            && terms
                .iter()
                .all(|t| t.as_bytes() == finder.needle() || text.contains(t))
        {
            matches.push((count, text));
        }
        count += 1;
        *remaining -= 1;
    }
    if count == 0 || declared.is_some_and(|n| count != n) {
        return Err(Error::Invalid);
    }
    Ok(matches)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_pages_check_crc_without_inflating() {
        let mut texts = Vec::new();
        put(&mut texts, b"abc 1234").expect("text");
        let mut frames = Vec::new();
        // Valid frame checksums with deliberately invalid field payloads.
        let mut group = Group::default();
        group
            .add(&mut frames, &texts, b"bad attributes")
            .expect("page");
        group.flush(&mut frames).expect("flush");
        let skip = |mut input: &[u8]| {
            let header = Directory::default().next(&mut input, Version::Grouped, 1)?;
            header.skip(
                &mut input,
                &[bit(b"9999")],
                &mut 1,
                &|_, _| Ok(false),
                &mut Directory::default(),
            )
        };
        assert!(skip(&frames).expect("skip"));
        let end = frames.len() - 1;
        frames[end] ^= 1;
        assert!(skip(&frames).is_err());
    }

    fn check_pair(mut input: &[u8], version: Version) -> Result<Vec<Record>, Error> {
        let header = Header::read(&mut input, version, 1)?;
        full_page(&mut input, &mut 1, &mut None, &header)
    }

    #[test]
    fn legacy_filters_and_checked_spans() {
        let mut texts = Vec::new();
        put(&mut texts, b"abc 1234").expect("text");
        let mut attrs = 1_i64.to_le_bytes().to_vec();
        for field in [b"a".as_slice(), b"1", b""] {
            put(&mut attrs, field).expect("field");
        }
        let mut pair = Vec::new();
        write_block(&mut pair, 5, &texts).expect("texts");
        write_block(&mut pair, 6, &attrs).expect("attrs");
        let length = slot(pair.len()).expect("size");
        for span in [
            None,
            Some(length),
            Some(length - 1),
            Some(length + 1),
            Some(0),
            Some(u32::MAX),
        ] {
            let mut mask = summary(&texts).expect("mask");
            let version = span.map_or(Version::Filtered, |n| {
                mask.extend(n.to_le_bytes());
                Version::Seekable
            });
            let mut frames = Vec::new();
            write_block(&mut frames, 7, &mask).expect("header");
            frames.extend(&pair);
            let result = check_pair(&frames, version);
            assert_eq!(result.is_ok(), span.is_none() || span == Some(length));
        }
    }

    #[test]
    fn full_check_rejects_inconsistent_summary_even_with_valid_crc() {
        let mut texts = Vec::new();
        put(&mut texts, b"abc 1234").expect("text");
        let mut frames = Vec::new();
        let mut mask = summary(&texts).expect("summary");
        mask[0] ^= 1;
        write_block(&mut frames, 7, &mask).expect("mask");
        write_block(&mut frames, 5, &texts).expect("texts");
        let mut attrs = 1_i64.to_le_bytes().to_vec();
        for field in [b"a".as_slice(), b"1", b""] {
            put(&mut attrs, field).expect("field");
        }
        write_block(&mut frames, 6, &attrs).expect("attrs");
        assert!(check_pair(&frames, Version::Filtered).is_err());
    }
}
