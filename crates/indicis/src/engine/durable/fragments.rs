//! Bounded, exact bitmaps for frequent one to four byte fragments.
use super::{Error, Zeroizing};
use std::collections::HashMap;
use zeroize::Zeroize;

#[derive(Default)]
pub(super) struct Fragments {
    pub(super) lists: Vec<(u64, Vec<u64>)>,
}

pub(super) fn key(bytes: &[u8]) -> u64 {
    bytes.iter().fold(1, |v, &b| (v << 8) | u64::from(b))
}
fn windows(text: &str, mut visit: impl FnMut(u64)) {
    for word in text.split_whitespace() {
        let mut suffix = 0u64;
        for (i, &b) in word.as_bytes().iter().enumerate() {
            suffix = (suffix << 8) | u64::from(b);
            for n in 1..=4.min(i + 1) {
                let marker = 1u64 << (8 * n);
                visit(marker | (suffix & (marker - 1)));
            }
        }
    }
}
impl Fragments {
    pub fn build(texts: &[&str]) -> Self {
        Self::select(texts, true)
    }
    pub fn select(texts: &[&str], adaptive: bool) -> Self {
        if texts.len() < 64 {
            return Self::default();
        }
        // Sampling only chooses which lists to store. Every bit is exact.
        let mut counts = HashMap::<u64, (usize, usize)>::new();
        for (i, text) in texts
            .iter()
            .step_by((texts.len() / 64).max(1))
            .take(64)
            .enumerate()
        {
            if text.len() > 1024 {
                continue;
            }
            windows(text, |k| {
                let v = counts.entry(k).or_default();
                if v.1 != i + 1 {
                    v.0 += 1;
                    v.1 = i + 1;
                }
            });
        }
        // Select recurring word prefixes even if sampling missed them. Build
        // their postings over all positions, including infixes of other words.
        let mut prefixes = HashMap::new();
        if adaptive {
            for text in texts.iter().step_by(texts.len().div_ceil(4096)).take(4096) {
                for prefix in text
                    .split_whitespace()
                    .filter_map(|t| t.as_bytes().get(..4))
                {
                    let k = key(prefix);
                    if prefixes.len() < 512 || prefixes.contains_key(&k) {
                        *prefixes.entry(k).or_insert(0usize) += 1;
                    }
                }
            }
            prefixes.retain(|_, n| *n >= 2);
            for &k in prefixes.keys() {
                counts.entry(k).or_default().0 += 64;
            }
        }
        let mut keys: Vec<_> = counts
            .into_iter()
            .filter(|(_, v)| v.0 >= 2)
            .map(|(k, v)| (std::cmp::Reverse(v.0), k))
            .collect();
        keys.sort_unstable();
        keys.truncate(48);
        let mut lists: Vec<_> = keys
            .into_iter()
            .map(|(_, k)| (k, vec![0u64; texts.len().div_ceil(64)]))
            .collect();
        lists.sort_unstable_by_key(|v| v.0);
        // An open-addressed table keeps the inner loop allocation-free.
        let mut table = [None; 128];
        for (i, (k, _)) in lists.iter().enumerate() {
            let mut pos = hash(*k);
            while table[pos].is_some() {
                pos = (pos + 1) % 128;
            }
            table[pos] = Some((*k, i));
        }
        for (i, group) in texts.chunks(64).enumerate() {
            // A repeated page has identical membership for every fragment.
            // Populate its word in one pass, masking the unused tail bits.
            let uniform = group[1..].iter().all(|text| *text == group[0]);
            for (bit, text) in group.iter().enumerate() {
                let mask = if uniform {
                    u64::MAX >> (64 - group.len())
                } else {
                    1 << bit
                };
                windows(text, |k| {
                    let mut pos = hash(k);
                    while let Some((candidate, j)) = table[pos] {
                        if k == candidate {
                            lists[j].1[i] |= mask;
                            break;
                        }
                        pos = (pos + 1) % 128;
                    }
                });
                if uniform {
                    break;
                }
            }
        }
        // High-entropy lists cost nearly a bit per row even after compression.
        // Keep clustered lists on disk. Omitted fragments use exact matching.
        lists.retain(|(k, bits)| {
            prefixes.contains_key(k)
                || bits.iter().filter(|&&w| w == 0 || w == u64::MAX).count() * 4 >= bits.len()
        });
        Self { lists }
    }
    pub fn encode(&self) -> Zeroizing<Vec<u8>> {
        let mut bytes = Zeroizing::new(Vec::new());
        for (k, bits) in &self.lists {
            bytes.extend(k.to_le_bytes());
            for word in bits {
                bytes.extend(word.to_le_bytes());
            }
        }
        bytes
    }
    pub fn decode(bytes: &[u8], count: usize) -> Result<Self, Error> {
        let stride = (1 + count.div_ceil(64)) * 8;
        if !bytes.len().is_multiple_of(stride) || bytes.len() / stride > 48 {
            return Err(Error::Invalid);
        }
        let mut lists = Vec::new();
        for list in bytes.chunks_exact(stride) {
            let mut words = list
                .as_chunks::<8>()
                .0
                .iter()
                .copied()
                .map(u64::from_le_bytes);
            let k = words.next().ok_or(Error::Invalid)?;
            let bits: Vec<_> = words.collect();
            if !count.is_multiple_of(64) && bits.last().is_some_and(|v| v >> (count % 64) != 0) {
                return Err(Error::Invalid);
            }
            if lists.last().is_some_and(|(prior, _)| *prior >= k) {
                return Err(Error::Invalid);
            }
            lists.push((k, bits));
        }
        Ok(Self { lists })
    }
    pub fn restrict(&self, terms: &[&str], count: usize) -> (Vec<u64>, bool) {
        let mut mask = vec![u64::MAX; count.div_ceil(64)];
        if !count.is_multiple_of(64) {
            mask[count / 64] = (1 << (count % 64)) - 1;
        }
        let mut exact = true;
        for term in terms {
            let n = term.len().min(4);
            if n == 0 {
                continue;
            }
            exact &= term.len() <= 4;
            for w in term.as_bytes().windows(n) {
                let k = key(w);
                if let Ok(i) = self.lists.binary_search_by_key(&k, |v| v.0) {
                    for (a, b) in mask.iter_mut().zip(&self.lists[i].1) {
                        *a &= *b;
                    }
                } else {
                    exact = false;
                }
            }
        }
        (mask, exact)
    }
}
const fn hash(k: u64) -> usize {
    (k.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 57) as usize
}

impl Drop for Fragments {
    fn drop(&mut self) {
        for (k, bits) in &mut self.lists {
            k.zeroize();
            bits.zeroize();
        }
    }
}

#[test]
fn sample_across_pages_and_keep_infix_matches() {
    let mut rows = vec!["other"; 16384];
    for text in rows.iter_mut().skip(8196).step_by(256) {
        *text = "rare";
    }
    rows[1] = "unrare";
    let fragment = key(b"rare");
    let lists = Fragments::build(&rows);
    let (_, bits) = lists
        .lists
        .iter()
        .find(|v| v.0 == fragment)
        .expect("prefix");
    for (i, text) in rows.iter().enumerate() {
        assert_eq!(bits[i / 64] >> (i % 64) & 1 == 1, text.contains("rare"));
    }
}

#[test]
fn repeated_words_keep_exact_tail_bits() {
    for n in [64, 65, 127, 128, 129, 4095, 4096] {
        let mut texts = vec!["repeat"; n];
        texts[0] = "other";
        let encoded = Fragments::build(&texts).encode();
        let decoded = Fragments::decode(&encoded, n).expect("valid tail");
        let (bits, exact) = decoded.restrict(&["repe"], n);
        assert!(exact);
        assert_eq!(bits[0], u64::MAX - 1);
        assert_eq!(
            bits.iter().map(|v| v.count_ones() as usize).sum::<usize>(),
            n - 1
        );
    }
}
