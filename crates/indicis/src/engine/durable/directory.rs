//! Binary directory pages (`IDIR` v1) moving per-block descriptors out of `commit-*` roots.
use super::{Block, Deserialize, Error, LIMIT, Serialize, Storage, codec, valid_block};
use sha2::{Digest, Sha256};
use std::io::Read;
use zeroize::Zeroizing;

const MAGIC: &[u8; 4] = b"IDIR";
const VERSION: u8 = 1;
const FLAG_COMPRESSED: u8 = 1 << 0;
const FLAG_BINARY: u8 = 1 << 1;
const FLAG_LATEST: u8 = 1 << 2;
const FLAG_CODEC: u8 = 1 << 3;
const KNOWN_FLAGS: u8 = FLAG_COMPRESSED | FLAG_BINARY | FLAG_LATEST | FLAG_CODEC;
const GRAMS: usize = 256;
// Each block entry is at least 32 (digest) + 4 (count) + 1 (flags) + 2048 (grams).
const MIN_ENTRY: usize = 32 + 4 + 1 + GRAMS * 8;

/// Root-level summary for one immutable, content-addressed bucket directory page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DirEntry {
    pub name: String,
    pub count: usize,
    pub rows: usize,
    pub compressed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<u32>,
    pub all_binary: bool,
}

impl DirEntry {
    pub(super) fn validate(&self) -> Result<(), Error> {
        if !valid_dir(&self.name) || self.count == 0 || self.rows == 0 {
            return Err(Error::Invalid);
        }
        if let Some(level) = self.codec {
            codec::check(level)?;
            if self.compressed != (level != 0) {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }
}

pub(super) fn dir_id(data: &[u8]) -> String {
    crate::digest_path("dir-", &Sha256::digest(data), "")
}

pub(super) fn valid_dir(name: &str) -> bool {
    name.strip_prefix("dir-").is_some_and(|v| {
        v.len() == 64
            && v.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    })
}

fn parse_digest(name: &str) -> Result<[u8; 32], Error> {
    let hex = name.strip_prefix("block-").ok_or(Error::Invalid)?;
    if hex.len() != 64 {
        return Err(Error::Invalid);
    }
    let mut out = [0u8; 32];
    let bytes = hex.as_bytes();
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

const fn hex_nibble(b: u8) -> Result<u8, Error> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        _ => Err(Error::Invalid),
    }
}

/// Encode a non-empty bucket's block descriptors into an `IDIR` v1 object.
pub(super) fn encode(
    blocks: &[Block],
    compression: u32,
) -> Result<(DirEntry, Zeroizing<Vec<u8>>), Error> {
    if blocks.is_empty() {
        return Err(Error::Invalid);
    }
    codec::check(compression)?;
    let mut raw = Zeroizing::new(Vec::with_capacity(
        5 + blocks.len().saturating_mul(MIN_ENTRY + 12),
    ));
    raw.extend_from_slice(MAGIC);
    raw.push(VERSION);
    let count = u32::try_from(blocks.len()).map_err(|_| Error::Limit)?;
    raw.extend_from_slice(&count.to_le_bytes());

    let mut rows = 0usize;
    let mut all_binary = true;
    for b in blocks {
        if !valid_block(&b.name) || b.grams.len() != GRAMS || b.count == 0 {
            return Err(Error::Invalid);
        }
        if let Some(level) = b.codec {
            codec::check(level)?;
            if b.compressed != (level != 0) {
                return Err(Error::Invalid);
            }
        }
        rows = rows.checked_add(b.count).ok_or(Error::Limit)?;
        all_binary &= b.binary;

        raw.extend_from_slice(&parse_digest(&b.name)?);
        let b_count = u32::try_from(b.count).map_err(|_| Error::Limit)?;
        raw.extend_from_slice(&b_count.to_le_bytes());

        let mut flags = 0u8;
        if b.compressed {
            flags |= FLAG_COMPRESSED;
        }
        if b.binary {
            flags |= FLAG_BINARY;
        }
        if b.latest.is_some() {
            flags |= FLAG_LATEST;
        }
        if b.codec.is_some() {
            flags |= FLAG_CODEC;
        }
        raw.push(flags);
        if let Some(ts) = b.latest {
            raw.extend_from_slice(&ts.to_le_bytes());
        }
        if let Some(level) = b.codec {
            raw.extend_from_slice(&level.to_le_bytes());
        }
        for &word in &b.grams {
            raw.extend_from_slice(&word.to_le_bytes());
        }
    }

    let payload = if compression == 0 {
        raw
    } else {
        codec::encode(raw, compression)?
    };
    if payload.len() as u64 > LIMIT {
        return Err(Error::Limit);
    }
    let entry = DirEntry {
        name: dir_id(&payload),
        count: blocks.len(),
        rows,
        compressed: compression != 0,
        codec: Some(compression),
        all_binary,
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
    fn i64(&mut self) -> Result<i64, Error> {
        Ok(i64::from_le_bytes(self.fixed()?))
    }
    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.fixed()?))
    }
}

/// Decode and strictly validate an `IDIR` v1 payload against its root [`DirEntry`].
pub(super) fn decode(raw: &[u8], entry: &DirEntry) -> Result<Vec<Block>, Error> {
    entry.validate()?;
    let mut cur = Cursor(raw);
    if &cur.fixed::<4>()? != MAGIC || cur.byte()? != VERSION {
        return Err(Error::Invalid);
    }
    let count = usize::try_from(cur.u32()?).map_err(|_| Error::Limit)?;
    if count != entry.count || count > cur.0.len() / MIN_ENTRY {
        return Err(Error::Invalid);
    }
    let mut blocks = Vec::with_capacity(count);
    let mut rows = 0usize;
    let mut all_binary = true;
    for _ in 0..count {
        let digest = cur.fixed::<32>()?;
        let name = crate::digest_path("block-", &digest, "");
        let b_count = usize::try_from(cur.u32()?).map_err(|_| Error::Limit)?;
        if b_count == 0 {
            return Err(Error::Invalid);
        }
        let flags = cur.byte()?;
        if flags & !KNOWN_FLAGS != 0 {
            return Err(Error::Invalid);
        }
        let compressed = flags & FLAG_COMPRESSED != 0;
        let binary = flags & FLAG_BINARY != 0;
        let latest = if flags & FLAG_LATEST != 0 {
            Some(cur.i64()?)
        } else {
            None
        };
        let block_codec = if flags & FLAG_CODEC != 0 {
            let level = cur.u32()?;
            codec::check(level)?;
            if compressed != (level != 0) {
                return Err(Error::Invalid);
            }
            Some(level)
        } else {
            None
        };
        let mut grams = Vec::with_capacity(GRAMS);
        for _ in 0..GRAMS {
            grams.push(cur.u64()?);
        }
        rows = rows.checked_add(b_count).ok_or(Error::Limit)?;
        all_binary &= binary;
        blocks.push(Block {
            latest,
            name,
            compressed,
            codec: block_codec,
            binary,
            grams,
            count: b_count,
        });
    }
    if !cur.0.is_empty() || rows != entry.rows || all_binary != entry.all_binary {
        return Err(Error::Invalid);
    }
    Ok(blocks)
}

/// Fetch, verify digest, decompress if needed, and decode a directory page from storage.
pub(super) fn read(store: &impl Storage, entry: &DirEntry) -> Result<Vec<Block>, Error> {
    entry.validate()?;
    let data = store.get(&entry.name)?;
    if dir_id(&data) != entry.name {
        return Err(Error::Invalid);
    }
    let raw = if entry.compressed {
        codec::decode(&data)?
    } else {
        data
    };
    decode(&raw, entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_block(byte: u8, count: usize, binary: bool, latest: Option<i64>) -> Block {
        let name = crate::digest_path("block-", &[byte; 32], "");
        Block {
            latest,
            name,
            compressed: false,
            codec: Some(0),
            binary,
            grams: (0..GRAMS).map(|i| (i as u64) ^ u64::from(byte)).collect(),
            count,
        }
    }

    #[test]
    fn roundtrip_raw_and_compressed() {
        let blocks = vec![
            sample_block(0x11, 100, true, Some(1_700_000_000)),
            sample_block(0xab, 42, false, None),
        ];
        for compression in [0, codec::DEFAULT] {
            let (entry, payload) = encode(&blocks, compression).expect("encode");
            assert!(valid_dir(&entry.name));
            assert_eq!(entry.count, 2);
            assert_eq!(entry.rows, 142);
            assert!(!entry.all_binary);
            assert_eq!(entry.compressed, compression != 0);
            let raw = if entry.compressed {
                codec::decode(&payload).expect("decompress")
            } else {
                payload
            };
            let decoded = decode(&raw, &entry).expect("decode");
            assert_eq!(decoded.len(), blocks.len());
            for (got, want) in decoded.iter().zip(&blocks) {
                assert_eq!(got.name, want.name);
                assert_eq!(got.count, want.count);
                assert_eq!(got.latest, want.latest);
                assert_eq!(got.compressed, want.compressed);
                assert_eq!(got.codec, want.codec);
                assert_eq!(got.binary, want.binary);
                assert_eq!(got.grams, want.grams);
            }
        }
    }

    #[test]
    fn reject_corruption_and_mismatches() {
        let blocks = vec![sample_block(0x01, 10, true, Some(99))];
        let (entry, raw) = encode(&blocks, 0).expect("encode");

        // Reject empty input.
        assert!(matches!(encode(&[], 0), Err(Error::Invalid)));

        // Reject truncations and trailing garbage.
        assert!(matches!(
            decode(&raw[..raw.len() - 1], &entry),
            Err(Error::Invalid)
        ));
        let mut trailing = raw.to_vec();
        trailing.push(0);
        assert!(matches!(decode(&trailing, &entry), Err(Error::Invalid)));

        // Reject bad magic and unknown version.
        let mut bad_magic = raw.to_vec();
        bad_magic[0] = b'X';
        assert!(matches!(decode(&bad_magic, &entry), Err(Error::Invalid)));
        let mut bad_ver = raw.to_vec();
        bad_ver[4] = 2;
        assert!(matches!(decode(&bad_ver, &entry), Err(Error::Invalid)));

        // Reject forged huge count before Vec::with_capacity pre-allocation.
        let mut forged = Vec::with_capacity(9);
        forged.extend_from_slice(MAGIC);
        forged.push(VERSION);
        forged.extend_from_slice(&u32::MAX.to_le_bytes());
        let forged_entry = DirEntry {
            name: dir_id(&forged),
            count: u32::MAX as usize,
            rows: 1,
            compressed: false,
            codec: Some(0),
            all_binary: true,
        };
        assert!(matches!(
            decode(&forged, &forged_entry),
            Err(Error::Invalid)
        ));

        // Reject summary mismatches.
        let mut bad_rows = entry.clone();
        bad_rows.rows += 1;
        assert!(matches!(decode(&raw, &bad_rows), Err(Error::Invalid)));
        let mut bad_bin = entry.clone();
        bad_bin.all_binary = false;
        assert!(matches!(decode(&raw, &bad_bin), Err(Error::Invalid)));
        let mut bad_count = entry;
        bad_count.count += 1;
        assert!(matches!(decode(&raw, &bad_count), Err(Error::Invalid)));
    }
}
