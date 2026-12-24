//! Deterministic hashing and `ISPL` v1 binary codec for offloading [`Derived`] chunks.
use super::{Derived, HashMap, Prepared, predicates::Column, terms::Dictionary};
use crate::{Error, Token};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    hash::{Hash, Hasher},
    io::Read,
    sync::atomic::{AtomicU64, Ordering},
};
use zeroize::Zeroizing;

const MAGIC: &[u8; 4] = b"ISPL";
const VERSION: u8 = 1;
// Header: magic (4) + version (1) + field_count (4) + seed (16) + ram_bytes (8) + sha256 (32).
const HEADER_LEN: usize = 4 + 1 + 4 + 16 + 8 + 32;

/// Deterministic keyed hasher whose seed can be persisted inside `ISPL` headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SeededHash {
    seed: [u64; 2],
}

impl Default for SeededHash {
    fn default() -> Self {
        static SEED_SEQ: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);
        let a = mix(SEED_SEQ.fetch_add(1, Ordering::Relaxed));
        let b = mix(a.wrapping_add(0xbf58_476d_1ce4_e5b9));
        Self { seed: [a, b] }
    }
}

const fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

impl SeededHash {
    pub(super) const fn from_seed(seed: [u64; 2]) -> Self {
        Self { seed }
    }
    pub(super) const fn seed(self) -> [u64; 2] {
        self.seed
    }
    pub(super) fn hash_one(self, value: impl Hash) -> u64 {
        let mut h = KeyedHasher {
            state: self.seed[0] ^ self.seed[1].rotate_left(17),
            mult: self.seed[1] | 1,
        };
        value.hash(&mut h);
        h.finish()
    }
}

struct KeyedHasher {
    state: u64,
    mult: u64,
}

impl Hasher for KeyedHasher {
    fn finish(&self) -> u64 {
        mix(self.state)
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.state = (self.state ^ u64::from(b)).wrapping_mul(self.mult);
        }
    }
}

fn put_u32(out: &mut Vec<u8>, v: usize) -> Result<(), Error> {
    let n = u32::try_from(v).map_err(|_| Error::Limit)?;
    out.extend_from_slice(&n.to_le_bytes());
    Ok(())
}

fn put_u16_slice(out: &mut Vec<u8>, slice: &[u16]) -> Result<(), Error> {
    put_u32(out, slice.len())?;
    for &v in slice {
        out.extend_from_slice(&v.to_le_bytes());
    }
    Ok(())
}

fn put_str(out: &mut Vec<u8>, s: &str) -> Result<(), Error> {
    put_u32(out, s.len())?;
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

/// Encode a [`Derived`] chunk into an `ISPL` v1 payload with SHA-256 integrity.
///
/// # Errors
/// Returns [`Error::Limit`] if any count exceeds `u32::MAX`.
#[allow(dead_code)] // Wired into Resident offload in #111 Slice 3.
pub(super) fn encode(derived: &Derived) -> Result<Zeroizing<Vec<u8>>, Error> {
    let mut body = Zeroizing::new(Vec::new());

    // 1. Trigram hash posting lists.
    put_u32(&mut body, derived.lists.len())?;
    for (&hash, ids) in &derived.lists {
        body.extend_from_slice(&hash.to_le_bytes());
        put_u16_slice(&mut body, ids)?;
    }

    // 2. Term dictionary.
    let (dict_fields, uncovered) = derived.dictionary.parts();
    put_u16_slice(&mut body, uncovered)?;
    put_u32(&mut body, dict_fields.len())?;
    for (&field, terms) in dict_fields {
        put_u32(&mut body, field)?;
        put_u32(&mut body, terms.len())?;
        for (term, ids) in terms {
            put_str(&mut body, term)?;
            put_u16_slice(&mut body, ids)?;
        }
    }

    // 3. Equality predicate columns.
    put_u32(&mut body, derived.columns.len())?;
    for (name, col) in &derived.columns {
        put_str(&mut body, name)?;
        let parts = col.parts();
        put_u32(&mut body, parts.present.len())?;
        for &w in parts.present {
            body.extend_from_slice(&w.to_le_bytes());
        }
        put_u32(&mut body, parts.nulls.len())?;
        for &w in parts.nulls {
            body.extend_from_slice(&w.to_le_bytes());
        }
        put_u32(&mut body, parts.labels.len())?;
        for (label, ids) in parts.labels {
            put_str(&mut body, label)?;
            put_u16_slice(&mut body, ids)?;
        }
        put_u32(&mut body, parts.numbers.len())?;
        for (&num, ids) in parts.numbers {
            body.extend_from_slice(&num.to_le_bytes());
            put_u16_slice(&mut body, ids)?;
        }
    }

    // 4. Prepared document analysis caches.
    put_u32(&mut body, derived.prepared.len())?;
    for row in &derived.prepared {
        put_u32(&mut body, row.len())?;
        for slot in row {
            match slot {
                None => body.push(0),
                Some(p) => {
                    body.push(1);
                    put_str(&mut body, p.folded())?;
                    put_u32(&mut body, p.tokens().len())?;
                    for tok in p.tokens() {
                        put_str(&mut body, &tok.term)?;
                        put_u32(&mut body, tok.start)?;
                        put_u32(&mut body, tok.end)?;
                    }
                }
            }
        }
    }

    let digest = Sha256::digest(&*body);
    let mut out = Zeroizing::new(Vec::with_capacity(HEADER_LEN + body.len()));
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    put_u32(&mut out, derived.field_count)?;
    let [s0, s1] = derived.hash.seed();
    out.extend_from_slice(&s0.to_le_bytes());
    out.extend_from_slice(&s1.to_le_bytes());
    out.extend_from_slice(&(derived.bytes as u64).to_le_bytes());
    out.extend_from_slice(&digest);
    out.extend_from_slice(&body);
    Ok(out)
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
    fn u32(&mut self) -> Result<usize, Error> {
        usize::try_from(u32::from_le_bytes(self.fixed()?)).map_err(|_| Error::Limit)
    }
    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.fixed()?))
    }
    fn i64(&mut self) -> Result<i64, Error> {
        Ok(i64::from_le_bytes(self.fixed()?))
    }
    fn check_count(&self, count: usize, min_bytes: usize) -> Result<(), Error> {
        if count > self.0.len() / min_bytes.max(1) {
            return Err(Error::Invalid);
        }
        Ok(())
    }
    fn u16_vec(&mut self) -> Result<Vec<u16>, Error> {
        let n = self.u32()?;
        self.check_count(n, 2)?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(u16::from_le_bytes(self.fixed()?));
        }
        Ok(out)
    }
    fn u64_vec(&mut self) -> Result<Vec<u64>, Error> {
        let n = self.u32()?;
        self.check_count(n, 8)?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.u64()?);
        }
        Ok(out)
    }
    fn string(&mut self) -> Result<String, Error> {
        let n = self.u32()?;
        self.check_count(n, 1)?;
        let (head, tail) = self.0.split_at_checked(n).ok_or(Error::Invalid)?;
        self.0 = tail;
        std::str::from_utf8(head)
            .map(str::to_owned)
            .map_err(|_| Error::Invalid)
    }
}

fn decode_prepared(cur: &mut Cursor<'_>) -> Result<Vec<Vec<Option<Prepared>>>, Error> {
    let row_count = cur.u32()?;
    cur.check_count(row_count, 4)?;
    let mut prepared = Vec::with_capacity(row_count);
    for _ in 0..row_count {
        let slot_count = cur.u32()?;
        cur.check_count(slot_count, 1)?;
        let mut row = Vec::with_capacity(slot_count);
        for _ in 0..slot_count {
            match cur.byte()? {
                0 => row.push(None),
                1 => {
                    let folded = cur.string()?;
                    let tok_count = cur.u32()?;
                    cur.check_count(tok_count, 12)?;
                    let mut tokens = Vec::with_capacity(tok_count);
                    for _ in 0..tok_count {
                        let term = cur.string()?;
                        let start = cur.u32()?;
                        let end = cur.u32()?;
                        tokens.push(Token { term, start, end });
                    }
                    row.push(Some(Prepared::from_parts(folded, tokens)));
                }
                _ => return Err(Error::Invalid),
            }
        }
        prepared.push(row);
    }
    Ok(prepared)
}

/// Decode and strictly verify an `ISPL` v1 payload back into a [`Derived`] chunk.
///
/// # Errors
/// Returns [`Error::Invalid`] for bad magic, version, checksum, truncation,
/// trailing bytes, or forged counts.
#[allow(dead_code)] // Wired into Resident offload in #111 Slice 3.
pub(super) fn decode(data: &[u8]) -> Result<Derived, Error> {
    if data.len() < HEADER_LEN {
        return Err(Error::Invalid);
    }
    let mut cur = Cursor(data);
    if &cur.fixed::<4>()? != MAGIC || cur.byte()? != VERSION {
        return Err(Error::Invalid);
    }
    let field_count = cur.u32()?;
    let seed = [cur.u64()?, cur.u64()?];
    let bytes = usize::try_from(cur.u64()?).map_err(|_| Error::Limit)?;
    let checksum = cur.fixed::<32>()?;
    if Sha256::digest(cur.0).as_slice() != checksum {
        return Err(Error::Invalid);
    }

    // 1. Trigram hash posting lists.
    let list_count = cur.u32()?;
    cur.check_count(list_count, 12)?;
    let mut lists = HashMap::with_capacity(list_count);
    for _ in 0..list_count {
        let hash = cur.u64()?;
        let ids = cur.u16_vec()?;
        lists.insert(hash, ids);
    }

    // 2. Term dictionary.
    let uncovered = cur.u16_vec()?;
    let dict_field_count = cur.u32()?;
    cur.check_count(dict_field_count, 8)?;
    let mut dict_fields = BTreeMap::new();
    for _ in 0..dict_field_count {
        let field = cur.u32()?;
        let term_count = cur.u32()?;
        cur.check_count(term_count, 8)?;
        let mut terms = BTreeMap::new();
        for _ in 0..term_count {
            let term = cur.string()?;
            let ids = cur.u16_vec()?;
            terms.insert(term, ids);
        }
        dict_fields.insert(field, terms);
    }

    // 3. Equality predicate columns.
    let col_count = cur.u32()?;
    cur.check_count(col_count, 20)?;
    let mut columns = HashMap::with_capacity(col_count);
    for _ in 0..col_count {
        let name = cur.string()?;
        let present = cur.u64_vec()?;
        let nulls = cur.u64_vec()?;
        let label_count = cur.u32()?;
        cur.check_count(label_count, 8)?;
        let mut labels = BTreeMap::new();
        for _ in 0..label_count {
            let label = cur.string()?;
            let ids = cur.u16_vec()?;
            labels.insert(label, ids);
        }
        let num_count = cur.u32()?;
        cur.check_count(num_count, 12)?;
        let mut numbers = BTreeMap::new();
        for _ in 0..num_count {
            let num = cur.i64()?;
            let ids = cur.u16_vec()?;
            numbers.insert(num, ids);
        }
        columns.insert(name, Column::from_parts(present, nulls, labels, numbers));
    }

    // 4. Prepared document analysis caches.
    let prepared = decode_prepared(&mut cur)?;

    if !cur.0.is_empty() {
        return Err(Error::Invalid);
    }

    Ok(Derived {
        dictionary: Dictionary::from_parts(dict_fields, uncovered),
        field_count,
        hash: SeededHash::from_seed(seed),
        lists,
        columns,
        prepared,
        charge_guard: None,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Analyser;

    #[test]
    fn roundtrip_preserves_hashes_dictionary_columns_and_prepared() {
        let mut d = Derived::default();
        let h = d.hash;
        d.field_count = 2;
        d.bytes = 1234;
        let k = h.hash_one((0usize, b"nee"));
        d.lists.insert(k, vec![0, 3, 7]);
        d.dictionary = Dictionary::from_parts(
            BTreeMap::from([(0, BTreeMap::from([("needle".to_owned(), vec![0, 3])]))]),
            vec![5],
        );
        d.columns.insert(
            "kind".to_owned(),
            Column::from_parts(
                vec![0b101],
                vec![0b010],
                BTreeMap::from([("doc".to_owned(), vec![0, 2])]),
                BTreeMap::from([(42_i64, vec![2])]),
            ),
        );
        d.prepared = vec![vec![Some(Prepared::new(Analyser::Simple2, "Needle Alpha"))]];

        let payload = encode(&d).expect("encode");
        let got = decode(&payload).expect("decode");
        assert_eq!(got.field_count, 2);
        assert_eq!(got.bytes, 1234);
        assert_eq!(got.hash.seed(), h.seed());
        assert_eq!(got.hash.hash_one((0usize, b"nee")), k);
        assert_eq!(got.lists.get(&k).map(Vec::as_slice), Some(&[0, 3, 7][..]));
        assert_eq!(got.dictionary.parts().1, &[5]);
        assert!(got.columns.contains_key("kind"));
        let p = got.prepared[0][0].as_ref().expect("prepared");
        assert_eq!(p.folded(), "needle alpha");
        assert!(!p.tokens().is_empty());
    }

    #[test]
    fn reject_corruption_truncation_and_forged_counts() {
        let d = Derived::default();
        let payload = encode(&d).expect("encode");

        assert!(matches!(
            decode(&payload[..payload.len() - 1]),
            Err(Error::Invalid)
        ));
        let mut extra = payload.to_vec();
        extra.push(0);
        assert!(matches!(decode(&extra), Err(Error::Invalid)));

        let mut bad_magic = payload.to_vec();
        bad_magic[0] = b'X';
        assert!(matches!(decode(&bad_magic), Err(Error::Invalid)));

        let mut bad_ver = payload.to_vec();
        bad_ver[4] = 2;
        assert!(matches!(decode(&bad_ver), Err(Error::Invalid)));

        // Forged huge list_count with valid SHA-256 checksum must fail before allocating.
        let forged_body = u32::MAX.to_le_bytes();
        let digest = Sha256::digest(forged_body);
        let mut forged = Vec::with_capacity(HEADER_LEN + 4);
        forged.extend_from_slice(MAGIC);
        forged.push(VERSION);
        forged.extend_from_slice(&0u32.to_le_bytes());
        forged.extend_from_slice(&[0u8; 16]);
        forged.extend_from_slice(&0u64.to_le_bytes());
        forged.extend_from_slice(&digest);
        forged.extend_from_slice(&forged_body);
        assert!(matches!(decode(&forged), Err(Error::Invalid)));
    }
}
