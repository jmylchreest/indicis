//! INDS version 1. Four independently compressed, length-delimited blocks.
use super::{DELETED, Error, MAX_ROWS, Posting, Record, Row, Segment, Zeroizing, slot};
use flate2::{Compression, bufread::DeflateDecoder, write::DeflateEncoder};
use std::io::{Read, Write};

mod paged;
pub use paged::RecentMerge;
const MAGIC: &[u8; 8] = b"INDS\x01\0\0\0";
const MAX: usize = 128 << 20;
type Buffer = Zeroizing<Vec<u8>>;

fn write_block(out: &mut impl Write, tag: u8, raw: &[u8]) -> Result<(), Error> {
    if raw.len() > MAX {
        return Err(Error::Limit);
    }
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(raw).map_err(|_| Error::Unavailable)?;
    let bytes = Zeroizing::new(encoder.finish().map_err(|_| Error::Unavailable)?);
    if bytes.len() > MAX {
        return Err(Error::Limit);
    }
    let mut head = vec![tag];
    head.extend(slot(raw.len())?.to_le_bytes());
    head.extend(slot(bytes.len())?.to_le_bytes());
    let mut crc = crc32fast::Hasher::new();
    crc.update(&head);
    crc.update(&bytes);
    head.extend(crc.finalize().to_le_bytes());
    out.write_all(&head)
        .and_then(|()| out.write_all(&bytes))
        .map_err(|_| Error::Unavailable)
}
fn read_block(input: &mut impl Read, tag: u8) -> Result<Buffer, Error> {
    decode_block(input, tag, true)
}
fn decode_block(input: &mut impl Read, tag: u8, inflate: bool) -> Result<Buffer, Error> {
    decode_limited(input, tag, inflate, MAX)
}

fn bounded_block(input: &mut impl Read, tag: u8, limit: usize) -> Result<Buffer, Error> {
    decode_limited(input, tag, true, limit)
}

fn decode_limited(
    input: &mut impl Read,
    tag: u8,
    inflate: bool,
    limit: usize,
) -> Result<Buffer, Error> {
    let mut head = [0; 13];
    input.read_exact(&mut head).map_err(|_| Error::Invalid)?;
    let mut data = &head[..];
    if take(&mut data, 1)? != [tag] {
        return Err(Error::Invalid);
    }
    let plain = number(&mut data)? as usize;
    let packed = number(&mut data)? as usize;
    let expected = number(&mut data)?;
    if plain > limit || packed > MAX.min(limit + 1024) {
        return Err(Error::Limit);
    }
    // Reserve for ordinary pages without trusting large lengths from disk.
    let mut bytes = Zeroizing::new(Vec::with_capacity(packed.min(65536)));
    input
        .take(packed as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Unavailable)?;
    let mut crc = crc32fast::Hasher::new();
    crc.update(&head[..9]);
    crc.update(&bytes);
    if bytes.len() != packed || crc.finalize() != expected {
        return Err(Error::Invalid);
    }
    if !inflate {
        return Ok(Buffer::default());
    }
    let mut raw = Zeroizing::new(Vec::with_capacity((plain + 1).min(65536)));
    let mut decoder = DeflateDecoder::new(bytes.as_slice());
    (&mut decoder)
        .take(plain as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| Error::Invalid)?;
    if raw.len() != plain || !decoder.into_inner().is_empty() {
        return Err(Error::Invalid);
    }
    Ok(raw)
}
fn put(buf: &mut Vec<u8>, value: &[u8]) -> Result<(), Error> {
    if value.len() > MAX || buf.len() + 4 + value.len() > MAX {
        return Err(Error::Limit);
    }
    buf.extend(slot(value.len())?.to_le_bytes());
    buf.extend_from_slice(value);
    Ok(())
}
fn take<'a>(s: &mut &'a [u8], len: usize) -> Result<&'a [u8], Error> {
    let (data, rest) = s.split_at_checked(len).ok_or(Error::Invalid)?;
    *s = rest;
    Ok(data)
}
fn number(s: &mut &[u8]) -> Result<u32, Error> {
    Ok(u32::from_le_bytes(
        take(s, 4)?.try_into().map_err(|_| Error::Invalid)?,
    ))
}
fn blob<'a>(s: &mut &'a [u8]) -> Result<&'a [u8], Error> {
    let len = number(s)? as usize;
    take(s, len)
}
fn dictionary(s: &mut &[u8], max: usize) -> Result<super::Strings, Error> {
    let count = number(s)? as usize;
    if count > MAX_ROWS || count > s.len() / 4 {
        return Err(Error::Limit);
    }
    let mut result = super::Strings::default();
    for _ in 0..count {
        let data = blob(s)?;
        if data.len() > max {
            return Err(Error::Limit);
        }
        result.add(std::str::from_utf8(data).map_err(|_| Error::Invalid)?)?;
    }
    Ok(result)
}
fn read_directory(input: &mut impl Read, expected: [u8; 8]) -> Result<Buffer, Error> {
    let mut magic = [0; 8];
    input.read_exact(&mut magic).map_err(|_| Error::Invalid)?;
    if magic != expected {
        return Err(Error::Invalid);
    }
    directory_body(input)
}
fn directory_body(input: &mut impl Read) -> Result<Buffer, Error> {
    let directory = read_block(input, 0)?;
    let (entries, remainder) = directory.as_chunks::<3>();
    if !remainder.is_empty() || entries.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(Error::Invalid);
    }
    Ok(directory)
}
impl Segment {
    /// Read just the first block to rule out a literal query. A positive result requires verification.
    /// For a layered timeline, only skip a search when every segment rules it out.
    /// A segment with no match may still supersede records from an older segment.
    /// # Errors
    /// Rejects unsupported requests and malformed directories. Unread blocks are not checked.
    pub fn might_match(mut input: impl Read, q: &super::Request) -> Result<bool, Error> {
        super::validate(q)?;
        let directory = read_directory(&mut input, *MAGIC)?;
        Ok(Self::directory_matches(&directory, q))
    }
    fn directory_matches(directory: &[u8], q: &super::Request) -> bool {
        for term in q.text.split_whitespace() {
            for gram in term.as_bytes().windows(3) {
                let mut lo = 0;
                let mut hi = directory.len() / 3;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    if &directory[3 * mid..3 * mid + 3] < gram {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                if directory.get(3 * lo..3 * lo + 3) != Some(gram) {
                    return false;
                }
            }
        }
        true
    }

    /// Write an immutable binary segment. Publish only after successful completion.
    /// # Errors
    /// Returns a limit error above 128 MiB per section or an I/O error.
    pub fn write_to(&self, mut out: impl Write) -> Result<(), Error> {
        out.write_all(MAGIC).map_err(|_| Error::Unavailable)?;
        let mut buf = Buffer::default();
        let mut grams: Vec<_> = self.grams.iter().collect();
        grams.sort_unstable_by_key(|(k, _)| **k);
        for (key, _) in &grams {
            buf.extend(*key);
        }
        write_block(&mut out, 0, &buf)?;
        let mut buf = Buffer::default();
        for dict in [&self.names, &self.texts] {
            buf.extend(slot(dict.len())?.to_le_bytes());
            for value in dict.iter() {
                put(&mut buf, value.as_bytes())?;
            }
        }
        write_block(&mut out, 1, &buf)?;
        let mut buf = Buffer::default();
        buf.extend(slot(self.rows.len())?.to_le_bytes());
        for r in &self.rows {
            buf.extend(r.rank.to_le_bytes());
            buf.extend(r.time.to_le_bytes());
            buf.extend(r.ns.to_le_bytes());
            buf.extend(r.text.to_le_bytes());
            put(&mut buf, r.id.get(&self.ids).as_bytes())?;
            if let Some(extra) = &r.extra {
                let payload =
                    Zeroizing::new(serde_json::to_vec(extra).map_err(|_| Error::Invalid)?);
                put(&mut buf, &payload)?;
            } else {
                put(&mut buf, &[])?;
            }
        }
        write_block(&mut out, 2, &buf)?;
        let mut buf = Buffer::default();
        for (key, posting) in grams {
            buf.extend(key);
            buf.extend(posting.prefix.to_le_bytes());
            put(&mut buf, &posting.bytes)?;
        }
        write_block(&mut out, 3, &buf)
    }
    /// Open from a bounded object stream. Checksums detect damage, not malicious updates.
    /// # Errors
    /// Rejects unknown versions, malformed references, corrupt blocks and trailing data.
    pub fn read_from(mut input: impl Read) -> Result<Self, Error> {
        let directory = read_directory(&mut input, *MAGIC)?;
        let mut seg = Self::default();
        {
            let dict = read_block(&mut input, 1)?;
            let mut s = dict.as_slice();
            seg.names = dictionary(&mut s, 256)?;
            seg.texts = dictionary(&mut s, 1 << 20)?;
            if !s.is_empty() || seg.names.iter().any(str::is_empty) {
                return Err(Error::Invalid);
            }
        }
        seg.read_rows(&read_block(&mut input, 2)?)?;
        seg.reindex()?;
        seg.read_postings(&read_block(&mut input, 3)?)?;
        if directory.len() / 3 != seg.grams.len()
            || directory
                .as_chunks::<3>()
                .0
                .iter()
                .any(|k| !seg.grams.contains_key(k))
        {
            return Err(Error::Invalid);
        }
        if input.read(&mut [0]).map_err(|_| Error::Unavailable)? != 0 {
            return Err(Error::Invalid);
        }
        Ok(seg)
    }
    fn read_rows(&mut self, mut s: &[u8]) -> Result<(), Error> {
        let count = number(&mut s)? as usize;
        if count > MAX_ROWS || count > s.len() / 29 {
            return Err(Error::Limit);
        }
        self.rows.reserve(count);
        for _ in 0..count {
            let rank = number(&mut s)?;
            let time = i64::from_le_bytes(take(&mut s, 8)?.try_into().map_err(|_| Error::Invalid)?);
            let ns = number(&mut s)?;
            let text = number(&mut s)?;
            let name = std::str::from_utf8(blob(&mut s)?).map_err(|_| Error::Invalid)?;
            if name.len() > 1024 {
                return Err(Error::Limit);
            }
            let id = super::Id::add(&mut self.ids, name)?;
            if name.is_empty()
                || ns as usize >= self.names.len()
                || text != DELETED && text as usize >= self.texts.len()
            {
                return Err(Error::Invalid);
            }
            let payload = blob(&mut s)?;
            let extra = if payload.is_empty() {
                None
            } else {
                if text == DELETED {
                    return Err(Error::Invalid);
                }
                let mut r: Record = serde_json::from_slice(payload).map_err(|_| Error::Invalid)?;
                if !r.id.is_empty()
                    || !r.text.is_empty()
                    || !r.namespace.is_empty()
                    || r.time != time
                {
                    return Err(Error::Invalid);
                }
                r.id.push_str(name);
                r.namespace.push_str(self.names.get(ns));
                r.validate()?;
                if self.texts.get(text).len()
                    + r.fields
                        .values()
                        .chain(r.tags.values().flatten())
                        .map(String::len)
                        .sum::<usize>()
                    > 1 << 20
                {
                    return Err(Error::Limit);
                }
                r.id.clear();
                r.namespace.clear();
                Some(Box::new(r))
            };
            if self
                .rows
                .last()
                .is_some_and(|prev| prev.time < time || prev.time == time && prev.rank >= rank)
            {
                return Err(Error::Invalid);
            }
            self.rows.push(Row {
                rank,
                time,
                ns,
                id,
                text,
                extra,
            });
        }
        if !s.is_empty() {
            return Err(Error::Invalid);
        }
        Ok(())
    }
    fn read_postings(&mut self, mut s: &[u8]) -> Result<(), Error> {
        while !s.is_empty() {
            let key: [u8; 3] = take(&mut s, 3)?.try_into().map_err(|_| Error::Invalid)?;
            let prefix = number(&mut s)?;
            if prefix as usize > self.texts.len() {
                return Err(Error::Invalid);
            }
            let mut bytes = blob(&mut s)?;
            let mut list = Posting {
                prefix,
                count: prefix as usize,
                last: prefix.saturating_sub(1),
                bytes: Vec::new(),
            };
            while !bytes.is_empty() {
                let mut delta = 0;
                for shift in (0..=28).step_by(7) {
                    let b = take(&mut bytes, 1)?[0];
                    if shift == 28 && b > 15 {
                        return Err(Error::Invalid);
                    }
                    delta |= u32::from(b & 127) << shift;
                    if b < 128 {
                        if shift != 0 && b == 0 {
                            return Err(Error::Invalid);
                        }
                        break;
                    }
                }
                let next = list.last.checked_add(delta).ok_or(Error::Invalid)?;
                if next as usize >= self.texts.len() || delta == 0 && list.count > 0 {
                    return Err(Error::Invalid);
                }
                list.add(next);
            }
            if list.count == 0 || self.grams.insert(key, list).is_some() {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }
}
