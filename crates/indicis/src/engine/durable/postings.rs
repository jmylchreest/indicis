//! Content-addressed, disk-backed immutable inverted posting segments (`IPST` v1).
//!
//! Each segment stores a sorted term dictionary pointing to delta-varint encoded
//! posting lists split into fixed [`POSTING_BLOCK`]-document blocks with per-block
//! skip metadata (`max_doc` and conservative `max_score` upper bound).
//!
//! Pure Rust over [`Storage`]: no OS mmap and no external dependencies.
use super::{Error, LIMIT, Storage, codec};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use zeroize::Zeroizing;

pub(super) mod weighted;
const MAGIC: &[u8; 4] = b"IPST";
const VERSION: u8 = 1;
const VERSION_V2: u8 = 2;
const FLAG_HAS_TRIGRAMS: u8 = 1 << 0;
const KNOWN_FLAGS: u8 = FLAG_HAS_TRIGRAMS;
/// Number of postings stored per compressed block.
pub const POSTING_BLOCK: usize = 128;
// Minimum encoded bytes per dictionary entry (4 term_len + 4 offset + 4 doc_freq + 4 block_count + 4 max_score).
const MIN_DICT_ENTRY: usize = 20;
// Encoded size of one skip descriptor (4 max_doc + 4 byte_offset + 4 byte_len + 4 max_score).
const SKIP_ENTRY_BYTES: usize = 16;

/// Compute the content-addressed object name for a posting segment payload.
#[must_use]
pub fn posting_id(data: &[u8]) -> String {
    crate::digest_path("post-", &Sha256::digest(data), "")
}

/// Validate a content-addressed `post-<sha256>` object name.
#[must_use]
pub fn valid_posting(name: &str) -> bool {
    name.strip_prefix("post-").is_some_and(|v| {
        v.len() == 64
            && v.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    })
}

/// Root-level descriptor for an immutable posting segment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostingEntry {
    /// Content-addressed `post-<sha256>` storage key.
    pub name: String,
    /// Number of indexed documents in this segment.
    pub doc_count: u32,
    /// Number of distinct terms in the dictionary.
    pub term_count: u32,
    /// Whether the payload is compressed via `codec`.
    pub compressed: bool,
}

impl PostingEntry {
    /// Validate object name and counts.
    /// # Errors
    /// Rejects malformed `post-<sha256>` names or empty document counts.
    pub fn validate(&self) -> Result<(), Error> {
        if !valid_posting(&self.name) || self.doc_count == 0 {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

/// One posting entry in a term's inverted list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Posting {
    /// Segment-local document ID (strictly ascending within a term list).
    pub doc: u32,
    /// Term frequency within the document.
    pub tf: u32,
    /// Precomputed contribution score for exact block-max upper bounds.
    pub score: f32,
}

/// Per-block skip metadata enabling doc-ID skipping and exact block-max top-K pruning.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkipBlock {
    /// Largest document ID stored in this block.
    pub max_doc: u32,
    /// Byte offset inside the postings payload region.
    pub offset: u32,
    /// Byte length of this block's delta-varint payload.
    pub len: u32,
    /// Conservative upper bound on any single posting's score in this block.
    pub max_score: f32,
}

/// Execution counters from a posting segment query.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PostingStats {
    /// Posting blocks whose payload was decoded.
    pub decoded_blocks: u64,
    /// Posting blocks skipped via skip-list `max_doc` or block-max `max_score`.
    pub skipped_blocks: u64,
    /// Individual postings evaluated.
    pub postings_seen: u64,
}

struct DictEntry {
    term: String,
    doc_freq: u32,
    max_score: f32,
    skips: Vec<SkipBlock>,
}

/// Encode a 3-byte window as a deterministic UTF-8 trigram key stored inside
/// `IPST` v1 segments alongside exact token keys.
#[must_use]
pub fn trigram_key(gram: &[u8]) -> String {
    debug_assert_eq!(gram.len(), 3);
    format!("\0g{:02x}{:02x}{:02x}", gram[0], gram[1], gram[2])
}

/// Decoded posting segment dictionary and raw block payload region.
pub struct PostingSegment {
    /// Number of documents covered by this segment.
    pub doc_count: u32,
    dict: Vec<DictEntry>,
    has_trigrams: bool,
    payload: Zeroizing<Vec<u8>>,
}

pub(super) fn write_varint(buf: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        #[allow(clippy::cast_possible_truncation)]
        buf.push((v as u8) | 0x80);
        v >>= 7;
    }
    #[allow(clippy::cast_possible_truncation)]
    buf.push(v as u8);
}

pub(super) fn read_varint(bytes: &[u8], pos: &mut usize) -> Result<u32, Error> {
    let mut val = 0_u32;
    let mut shift = 0_u32;
    loop {
        let &b = bytes.get(*pos).ok_or(Error::Invalid)?;
        *pos += 1;
        let part = u32::from(b & 0x7f);
        if shift >= 32 || (shift == 28 && part > 0x0f) {
            return Err(Error::Invalid);
        }
        val |= part << shift;
        if b & 0x80 == 0 {
            return Ok(val);
        }
        shift += 7;
    }
}

/// Conservative upward-rounded `f32` bound so floating-point rounding never
/// causes exact block-max pruning to drop a true top-K document.
#[inline]
const fn ceil_f32(v: f32) -> f32 {
    if !v.is_finite() {
        return f32::INFINITY;
    }
    v.next_up()
}

/// Encode sorted term posting lists into an immutable `IPST` v1 segment.
///
/// Each list must have strictly ascending `doc` IDs `< doc_count`.
/// # Errors
/// Rejects empty doc counts, unsorted/out-of-range doc IDs, or payloads exceeding the size limit.
pub fn encode(
    doc_count: u32,
    lists: &BTreeMap<String, Vec<Posting>>,
    compression: u32,
) -> Result<(PostingEntry, Zeroizing<Vec<u8>>), Error> {
    encode_with_flags(doc_count, lists, compression, false)
}

/// Encode sorted term posting lists into an immutable `IPST` v2 segment with an
/// explicit header flag indicating whether trigram keys (`\0g<hex>`) are indexed.
/// # Errors
/// Rejects empty doc counts, unsorted/out-of-range doc IDs, or payloads exceeding the size limit.
pub fn encode_with_flags(
    doc_count: u32,
    lists: &BTreeMap<String, Vec<Posting>>,
    compression: u32,
    has_trigrams: bool,
) -> Result<(PostingEntry, Zeroizing<Vec<u8>>), Error> {
    codec::check(compression)?;
    let mut dict_bytes = Vec::new();
    let mut block_bytes = Vec::new();
    let mut term_count = 0_u32;

    for (term, postings) in lists {
        if postings.is_empty() {
            continue;
        }
        term_count = term_count.checked_add(1).ok_or(Error::Limit)?;
        let term_len = u32::try_from(term.len()).map_err(|_| Error::Limit)?;
        let doc_freq = u32::try_from(postings.len()).map_err(|_| Error::Limit)?;

        let mut prev_global: Option<u32> = None;
        let mut list_max = f32::NEG_INFINITY;
        let mut skips = Vec::with_capacity(postings.len().div_ceil(POSTING_BLOCK));

        for chunk in postings.chunks(POSTING_BLOCK) {
            let offset = u32::try_from(block_bytes.len()).map_err(|_| Error::Limit)?;
            let mut block_max = f32::NEG_INFINITY;
            let mut prev = 0_u32;
            for (idx, p) in chunk.iter().enumerate() {
                if p.doc >= doc_count || !p.score.is_finite() {
                    return Err(Error::Invalid);
                }
                if let Some(pg) = prev_global
                    && p.doc <= pg
                {
                    return Err(Error::Invalid);
                }
                prev_global = Some(p.doc);
                let delta = if idx == 0 { p.doc } else { p.doc - prev };
                prev = p.doc;
                write_varint(&mut block_bytes, delta);
                write_varint(&mut block_bytes, p.tf);
                block_bytes.extend_from_slice(&p.score.to_le_bytes());
                block_max = block_max.max(p.score);
            }
            let end = u32::try_from(block_bytes.len()).map_err(|_| Error::Limit)?;
            let upper = ceil_f32(block_max);
            list_max = list_max.max(upper);
            skips.push(SkipBlock {
                max_doc: prev,
                offset,
                len: end - offset,
                max_score: upper,
            });
        }

        let skip_count = u32::try_from(skips.len()).map_err(|_| Error::Limit)?;
        dict_bytes.extend_from_slice(&term_len.to_le_bytes());
        dict_bytes.extend_from_slice(term.as_bytes());
        dict_bytes.extend_from_slice(&doc_freq.to_le_bytes());
        dict_bytes.extend_from_slice(&list_max.to_le_bytes());
        dict_bytes.extend_from_slice(&skip_count.to_le_bytes());
        for s in skips {
            dict_bytes.extend_from_slice(&s.max_doc.to_le_bytes());
            dict_bytes.extend_from_slice(&s.offset.to_le_bytes());
            dict_bytes.extend_from_slice(&s.len.to_le_bytes());
            dict_bytes.extend_from_slice(&s.max_score.to_le_bytes());
        }
    }

    let dict_len = u32::try_from(dict_bytes.len()).map_err(|_| Error::Limit)?;
    let flags = if has_trigrams { FLAG_HAS_TRIGRAMS } else { 0 };
    let mut raw = Zeroizing::new(Vec::with_capacity(
        18 + dict_bytes.len() + block_bytes.len(),
    ));
    raw.extend_from_slice(MAGIC);
    raw.push(VERSION_V2);
    raw.push(flags);
    raw.extend_from_slice(&doc_count.to_le_bytes());
    raw.extend_from_slice(&term_count.to_le_bytes());
    raw.extend_from_slice(&dict_len.to_le_bytes());
    raw.extend_from_slice(&dict_bytes);
    raw.extend_from_slice(&block_bytes);

    let payload = if compression == 0 {
        raw
    } else {
        codec::encode(raw, compression)?
    };
    if payload.len() as u64 > LIMIT {
        return Err(Error::Limit);
    }
    let entry = PostingEntry {
        name: posting_id(&payload),
        doc_count,
        term_count,
        compressed: compression != 0,
    };
    Ok((entry, payload))
}

struct Cursor<'a>(&'a [u8]);
impl Cursor<'_> {
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let mut buf = [0u8; N];
        self.0.read_exact(&mut buf).map_err(|_| Error::Invalid)?;
        Ok(buf)
    }
    fn byte(&mut self) -> Result<u8, Error> {
        Ok(self.fixed::<1>()?[0])
    }
    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.fixed()?))
    }
    fn f32(&mut self) -> Result<f32, Error> {
        Ok(f32::from_le_bytes(self.fixed()?))
    }
    const fn take(&mut self, n: usize) -> Result<&[u8], Error> {
        if self.0.len() < n {
            return Err(Error::Invalid);
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }
}

/// Decode and validate an `IPST` v1 payload.
/// # Errors
/// Rejects bad magic/version, forged counts before allocation, unsorted terms,
/// out-of-bounds skip offsets, or trailing garbage.
pub fn decode(raw: &[u8]) -> Result<PostingSegment, Error> {
    let mut cur = Cursor(raw);
    if &cur.fixed::<4>()? != MAGIC {
        return Err(Error::Invalid);
    }
    let version = cur.byte()?;
    let has_trigrams = match version {
        VERSION => false,
        VERSION_V2 => {
            let flags = cur.byte()?;
            if flags & !KNOWN_FLAGS != 0 {
                return Err(Error::Invalid);
            }
            flags & FLAG_HAS_TRIGRAMS != 0
        }
        _ => return Err(Error::Invalid),
    };
    let doc_count = cur.u32()?;
    let term_count = usize::try_from(cur.u32()?).map_err(|_| Error::Limit)?;
    let dict_len = usize::try_from(cur.u32()?).map_err(|_| Error::Limit)?;
    if term_count > dict_len / MIN_DICT_ENTRY && term_count > 0 {
        return Err(Error::Invalid);
    }
    if cur.0.len() < dict_len {
        return Err(Error::Invalid);
    }
    let (dict_slice, payload_slice) = cur.0.split_at(dict_len);
    let mut dcur = Cursor(dict_slice);

    let mut dict = Vec::with_capacity(term_count);
    let mut prev_term: Option<String> = None;
    for _ in 0..term_count {
        let tlen = usize::try_from(dcur.u32()?).map_err(|_| Error::Limit)?;
        let term = std::str::from_utf8(dcur.take(tlen)?)
            .map_err(|_| Error::Invalid)?
            .to_owned();
        if let Some(prev) = &prev_term
            && term <= *prev
        {
            return Err(Error::Invalid);
        }
        prev_term = Some(term.clone());
        let doc_freq = dcur.u32()?;
        let max_score = dcur.f32()?;
        let skip_count = usize::try_from(dcur.u32()?).map_err(|_| Error::Limit)?;
        if doc_freq == 0 || skip_count == 0 || skip_count > dcur.0.len() / SKIP_ENTRY_BYTES {
            return Err(Error::Invalid);
        }
        let mut skips = Vec::with_capacity(skip_count);
        for _ in 0..skip_count {
            let max_doc = dcur.u32()?;
            let offset = dcur.u32()?;
            let len = dcur.u32()?;
            let bmax = dcur.f32()?;
            let end = offset.checked_add(len).ok_or(Error::Invalid)?;
            if max_doc >= doc_count || end as usize > payload_slice.len() {
                return Err(Error::Invalid);
            }
            skips.push(SkipBlock {
                max_doc,
                offset,
                len,
                max_score: bmax,
            });
        }
        dict.push(DictEntry {
            term,
            doc_freq,
            max_score,
            skips,
        });
    }
    if !dcur.0.is_empty() {
        return Err(Error::Invalid);
    }
    Ok(PostingSegment {
        doc_count,
        dict,
        has_trigrams,
        payload: Zeroizing::new(payload_slice.to_vec()),
    })
}

/// Write an encoded posting segment idempotently into `store`.
/// # Errors
/// Returns storage or limit errors.
pub fn write(
    store: &mut impl Storage,
    doc_count: u32,
    lists: &BTreeMap<String, Vec<Posting>>,
    compression: u32,
) -> Result<PostingEntry, Error> {
    write_with_flags(store, doc_count, lists, compression, false)
}

/// Write an encoded `IPST` v2 posting segment with explicit trigram header flag.
/// # Errors
/// Returns storage or limit errors.
pub fn write_with_flags(
    store: &mut impl Storage,
    doc_count: u32,
    lists: &BTreeMap<String, Vec<Posting>>,
    compression: u32,
    has_trigrams: bool,
) -> Result<PostingEntry, Error> {
    let (entry, payload) = encode_with_flags(doc_count, lists, compression, has_trigrams)?;
    store_segment(store, entry, &payload)
}

fn store_segment(
    store: &mut impl Storage,
    entry: PostingEntry,
    data: &[u8],
) -> Result<PostingEntry, Error> {
    match store.create(&entry.name, data) {
        Ok(()) => Ok(entry),
        Err(Error::AlreadyExists) => {
            if store.get(&entry.name)?.as_slice() != data {
                return Err(Error::Invalid);
            }
            Ok(entry)
        }
        Err(e) => Err(e),
    }
}

/// Fetch, verify SHA-256 content ID, decompress if needed, and decode a posting segment.
/// # Errors
/// Rejects missing, corrupt, or digest-mismatched segments.
pub fn read(store: &impl Storage, entry: &PostingEntry) -> Result<PostingSegment, Error> {
    if !valid_posting(&entry.name) {
        return Err(Error::Invalid);
    }
    let data = store.get(&entry.name)?;
    codec::check_size(data.len())?;
    if posting_id(&data) != entry.name {
        return Err(Error::Invalid);
    }
    let raw = if entry.compressed {
        codec::decode(&data)?
    } else {
        data
    };
    let seg = decode(&raw)?;
    if seg.doc_count != entry.doc_count || seg.dict.len() != entry.term_count as usize {
        return Err(Error::Invalid);
    }
    Ok(seg)
}

impl PostingSegment {
    fn lookup(&self, term: &str) -> Option<&DictEntry> {
        self.dict
            .binary_search_by(|e| e.term.as_str().cmp(term))
            .ok()
            .map(|i| &self.dict[i])
    }

    fn decode_block(&self, skip: SkipBlock) -> Result<Vec<Posting>, Error> {
        let start = skip.offset as usize;
        let end = start + skip.len as usize;
        let bytes = self.payload.get(start..end).ok_or(Error::Invalid)?;
        let mut pos = 0;
        let mut prev = 0_u32;
        let mut out = Vec::with_capacity(POSTING_BLOCK);
        while pos < bytes.len() {
            let delta = read_varint(bytes, &mut pos)?;
            let doc = if out.is_empty() {
                delta
            } else {
                prev.checked_add(delta).ok_or(Error::Invalid)?
            };
            prev = doc;
            let tf = read_varint(bytes, &mut pos)?;
            let score_bytes: [u8; 4] = bytes
                .get(pos..pos + 4)
                .ok_or(Error::Invalid)?
                .try_into()
                .map_err(|_| Error::Invalid)?;
            pos += 4;
            let score = f32::from_le_bytes(score_bytes);
            if doc > skip.max_doc || !score.is_finite() {
                return Err(Error::Invalid);
            }
            out.push(Posting { doc, tf, score });
        }
        Ok(out)
    }

    /// Document frequency of `term` in this segment, or `0` if absent.
    #[must_use]
    pub fn doc_freq(&self, term: &str) -> u32 {
        self.lookup(term).map_or(0, |e| e.doc_freq)
    }

    /// Exact single-term top-`k` search using per-block `max_score` pruning.
    ///
    /// Returns `(doc_id, score)` ordered by descending score, then ascending `doc_id`.
    /// # Errors
    /// Rejects corrupt posting blocks.
    pub fn search_term_top_k(
        &self,
        term: &str,
        k: usize,
        stats: &mut PostingStats,
    ) -> Result<Vec<(u32, f32)>, Error> {
        if k == 0 {
            return Ok(Vec::new());
        }
        let Some(entry) = self.lookup(term) else {
            return Ok(Vec::new());
        };
        let mut best: Vec<(u32, f32)> = Vec::with_capacity(k);
        let threshold = |best: &[(u32, f32)]| -> Option<f32> {
            (best.len() == k).then(|| best[best.len() - 1].1)
        };
        for &skip in &entry.skips {
            if let Some(min_score) = threshold(&best)
                && skip.max_score < min_score
            {
                stats.skipped_blocks += 1;
                continue;
            }
            stats.decoded_blocks += 1;
            for p in self.decode_block(skip)? {
                stats.postings_seen += 1;
                insert_top_k(&mut best, k, p.doc, p.score);
            }
        }
        let _ = entry.max_score;
        Ok(best)
    }

    /// Exact multi-term AND intersection with block skip-list advancement.
    ///
    /// Sums each term's score for matching documents and returns `(doc_id, total_score)`
    /// sorted by descending score, then ascending `doc_id`.
    /// # Errors
    /// Rejects corrupt posting blocks.
    pub fn search_and_top_k(
        &self,
        terms: &[&str],
        k: usize,
        stats: &mut PostingStats,
    ) -> Result<Vec<(u32, f32)>, Error> {
        if terms.is_empty() || k == 0 {
            return Ok(Vec::new());
        }
        let mut entries: Vec<&DictEntry> = Vec::with_capacity(terms.len());
        for &t in terms {
            let Some(e) = self.lookup(t) else {
                return Ok(Vec::new());
            };
            entries.push(e);
        }
        // Drive intersection from the rarest term first to skip maximum blocks.
        entries.sort_by_key(|e| e.doc_freq);
        let lead = entries[0];
        let mut tail_cursors: Vec<(usize, usize, Vec<Posting>)> =
            entries[1..].iter().map(|_| (0, 0, Vec::new())).collect();
        let mut best: Vec<(u32, f32)> = Vec::with_capacity(k);

        for &skip in &lead.skips {
            let tail_upper: f64 = entries[1..].iter().map(|e| f64::from(e.max_score)).sum();
            if best.len() == k
                && f64::from(skip.max_score) + tail_upper < f64::from(best[best.len() - 1].1)
            {
                stats.skipped_blocks += 1;
                continue;
            }
            stats.decoded_blocks += 1;
            for p in self.decode_block(skip)? {
                stats.postings_seen += 1;
                let mut total = f64::from(p.score);
                let mut matched = true;
                for (i, other) in entries[1..].iter().enumerate() {
                    if let Some(s) = self.advance_to(other, &mut tail_cursors[i], p.doc, stats)? {
                        total += f64::from(s);
                    } else {
                        matched = false;
                        break;
                    }
                }
                if matched {
                    #[allow(clippy::cast_possible_truncation)]
                    insert_top_k(&mut best, k, p.doc, total as f32);
                }
            }
        }
        Ok(best)
    }

    /// Estimated retained memory footprint in bytes for cache accounting.
    #[must_use]
    pub fn approx_bytes(&self) -> usize {
        self.payload.len().saturating_add(
            self.dict
                .iter()
                .map(|e| {
                    size_of::<DictEntry>()
                        .saturating_add(e.term.len())
                        .saturating_add(e.skips.len().saturating_mul(size_of::<SkipBlock>()))
                })
                .sum::<usize>(),
        )
    }

    /// Fast O(log T) trigram-key intersection for literal terms of length `>= 3`.
    ///
    /// Returns `Ok(None)` if this segment does not contain trigram keys or any
    /// query term is shorter than 3 bytes, allowing the caller to fall back to
    /// [`Self::intersect_substring_and`] with zero accuracy loss.
    /// # Errors
    /// Rejects corrupt posting blocks.
    pub fn intersect_trigram_and(
        &self,
        terms: &[&str],
        stats: &mut PostingStats,
    ) -> Result<Option<Vec<u32>>, Error> {
        if !self.has_trigrams || terms.is_empty() || terms.iter().any(|t| t.len() < 3) {
            return Ok(None);
        }
        let mut gram_keys: Vec<String> = Vec::new();
        for &term in terms {
            for win in term.as_bytes().windows(3) {
                gram_keys.push(trigram_key(win));
            }
        }
        gram_keys.sort_unstable();
        gram_keys.dedup();
        let refs: Vec<&str> = gram_keys.iter().map(String::as_str).collect();
        self.intersect_and(&refs, stats).map(Some)
    }

    /// Return all document IDs where every query term appears as a substring of
    /// at least one indexed whitespace-delimited token in the document.
    ///
    /// Preserves exact substring/infix parity with `row.text.contains(term)`
    /// while still skipping all non-matching posting blocks and primary blocks.
    /// # Errors
    /// Rejects corrupt posting blocks.
    pub fn intersect_substring_and(
        &self,
        terms: &[&str],
        stats: &mut PostingStats,
    ) -> Result<Vec<u32>, Error> {
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let mut intersection: Option<Vec<u32>> = None;
        for &term in terms {
            let mut term_docs: Vec<u32> = Vec::new();
            for entry in &self.dict {
                if !entry.term.contains(term) {
                    continue;
                }
                for &skip in &entry.skips {
                    stats.decoded_blocks += 1;
                    for p in self.decode_block(skip)? {
                        stats.postings_seen += 1;
                        term_docs.push(p.doc);
                    }
                }
            }
            if term_docs.is_empty() {
                return Ok(Vec::new());
            }
            term_docs.sort_unstable();
            term_docs.dedup();
            intersection = Some(match intersection {
                None => term_docs,
                Some(prev) => {
                    let mut merged = Vec::new();
                    let (mut i, mut j) = (0, 0);
                    while i < prev.len() && j < term_docs.len() {
                        match prev[i].cmp(&term_docs[j]) {
                            std::cmp::Ordering::Less => i += 1,
                            std::cmp::Ordering::Greater => j += 1,
                            std::cmp::Ordering::Equal => {
                                merged.push(prev[i]);
                                i += 1;
                                j += 1;
                            }
                        }
                    }
                    merged
                }
            });
            if intersection.as_ref().is_some_and(Vec::is_empty) {
                return Ok(Vec::new());
            }
        }
        Ok(intersection.unwrap_or_default())
    }

    /// Return all matching document IDs for a multi-term AND intersection using
    /// skip-list block advancement, sorted in ascending document ID order.
    /// # Errors
    /// Rejects corrupt posting blocks.
    pub fn intersect_and(
        &self,
        terms: &[&str],
        stats: &mut PostingStats,
    ) -> Result<Vec<u32>, Error> {
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let mut entries: Vec<&DictEntry> = Vec::with_capacity(terms.len());
        for &t in terms {
            let Some(e) = self.lookup(t) else {
                return Ok(Vec::new());
            };
            entries.push(e);
        }
        entries.sort_by_key(|e| e.doc_freq);
        let lead = entries[0];
        let mut tail_cursors: Vec<(usize, usize, Vec<Posting>)> =
            entries[1..].iter().map(|_| (0, 0, Vec::new())).collect();
        let mut out = Vec::new();
        for &skip in &lead.skips {
            stats.decoded_blocks += 1;
            for p in self.decode_block(skip)? {
                stats.postings_seen += 1;
                let mut matched = true;
                for (i, other) in entries[1..].iter().enumerate() {
                    if self
                        .advance_to(other, &mut tail_cursors[i], p.doc, stats)?
                        .is_none()
                    {
                        matched = false;
                        break;
                    }
                }
                if matched {
                    out.push(p.doc);
                }
            }
        }
        Ok(out)
    }

    fn advance_to(
        &self,
        entry: &DictEntry,
        cursor: &mut (usize, usize, Vec<Posting>),
        target: u32,
        stats: &mut PostingStats,
    ) -> Result<Option<f32>, Error> {
        loop {
            while cursor.1 < cursor.2.len() && cursor.2[cursor.1].doc < target {
                cursor.1 += 1;
            }
            if cursor.1 < cursor.2.len() {
                let p = cursor.2[cursor.1];
                return Ok((p.doc == target).then_some(p.score));
            }
            if cursor.0 >= entry.skips.len() {
                return Ok(None);
            }
            // Skip entire blocks whose max_doc is strictly below target.
            while cursor.0 < entry.skips.len() && entry.skips[cursor.0].max_doc < target {
                cursor.0 += 1;
                stats.skipped_blocks += 1;
            }
            if cursor.0 >= entry.skips.len() {
                return Ok(None);
            }
            let skip = entry.skips[cursor.0];
            cursor.0 += 1;
            stats.decoded_blocks += 1;
            cursor.2 = self.decode_block(skip)?;
            cursor.1 = 0;
        }
    }
}

fn insert_top_k(best: &mut Vec<(u32, f32)>, k: usize, doc: u32, score: f32) {
    let cmp = |a: &(u32, f32), b: &(u32, f32)| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0));
    if best.len() == k && cmp(&(doc, score), &best[k - 1]).is_gt() {
        return;
    }
    let pos = best.partition_point(|item| cmp(item, &(doc, score)).is_lt());
    if pos < k {
        best.insert(pos, (doc, score));
        if best.len() > k {
            best.pop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_sample() -> BTreeMap<String, Vec<Posting>> {
        let mut lists = BTreeMap::new();
        // Common term spanning 4 blocks (512 docs), only doc 400 has a high score.
        let common: Vec<Posting> = (0_u32..512)
            .map(|doc| Posting {
                doc,
                tf: 1 + (doc % 3),
                score: if doc == 400 { 10.0 } else { 0.5 },
            })
            .collect();
        lists.insert("common".into(), common);
        // Rare term matching only 3 docs.
        lists.insert(
            "rare".into(),
            vec![
                Posting {
                    doc: 5,
                    tf: 1,
                    score: 1.0,
                },
                Posting {
                    doc: 250,
                    tf: 2,
                    score: 2.0,
                },
                Posting {
                    doc: 400,
                    tf: 4,
                    score: 3.0,
                },
            ],
        );
        // Skewed term with high scores only in first block.
        let skewed: Vec<Posting> = (0_u32..512)
            .map(|doc| Posting {
                doc,
                tf: 1,
                score: if doc < 5 {
                    100.0 - f32::from(u8::try_from(doc).expect("doc < 5"))
                } else {
                    0.1
                },
            })
            .collect();
        lists.insert("skewed".into(), skewed);
        lists
    }

    #[test]
    fn roundtrip_and_block_max_pruning_parity() {
        let lists = build_sample();
        for compression in [0, codec::DEFAULT] {
            let (entry, payload) = encode(512, &lists, compression).expect("encode");
            assert!(valid_posting(&entry.name));
            assert_eq!(entry.doc_count, 512);
            assert_eq!(entry.term_count, 3);
            let raw = if entry.compressed {
                codec::decode(&payload).expect("decompress")
            } else {
                payload
            };
            let seg = decode(&raw).expect("decode");

            // Skewed top-3 should skip blocks 1..4 via block-max upper bound.
            let mut stats = PostingStats::default();
            let got = seg
                .search_term_top_k("skewed", 3, &mut stats)
                .expect("top3");
            assert_eq!(got.len(), 3);
            assert_eq!(got[0].0, 0);
            assert_eq!(got[1].0, 1);
            assert_eq!(got[2].0, 2);
            assert_eq!(stats.skipped_blocks, 3);
            assert_eq!(stats.decoded_blocks, 1);

            // Multi-term AND intersection matches exact reference and skips blocks.
            let mut and_stats = PostingStats::default();
            let got_and = seg
                .search_and_top_k(&["common", "rare"], 10, &mut and_stats)
                .expect("and");
            assert_eq!(got_and.len(), 3);
            assert_eq!(got_and[0].0, 400);
            assert_eq!(got_and[1].0, 250);
            assert_eq!(got_and[2].0, 5);
            assert!(and_stats.skipped_blocks > 0);
        }
    }

    #[test]
    fn reject_corruption_and_forged_counts() {
        let lists = build_sample();
        let (_entry, raw) = encode(512, &lists, 0).expect("encode");
        assert!(matches!(decode(&raw[..raw.len() - 1]), Err(Error::Invalid)));
        let mut bad_magic = raw.to_vec();
        bad_magic[0] = b'X';
        assert!(matches!(decode(&bad_magic), Err(Error::Invalid)));
        let mut bad_ver = raw.to_vec();
        bad_ver[4] = 9;
        assert!(matches!(decode(&bad_ver), Err(Error::Invalid)));

        // Forged huge term_count rejected before Vec::with_capacity.
        let mut forged = Vec::new();
        forged.extend_from_slice(MAGIC);
        forged.push(VERSION);
        forged.extend_from_slice(&10_u32.to_le_bytes());
        forged.extend_from_slice(&u32::MAX.to_le_bytes());
        forged.extend_from_slice(&0_u32.to_le_bytes());
        assert!(matches!(decode(&forged), Err(Error::Invalid)));
    }
}
