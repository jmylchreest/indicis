//! IRB7 strings are local to a block. Every decoded value borrows its actual
//! bytes from the page, including references to a run or dictionary entry.
use super::super::postings::{read_varint, write_varint};
use super::{Columns, Error, Input, Record, put};
use std::collections::HashMap;

const PLAIN: u8 = 0;
const FIXED: u8 = 1;
const CONSTANT: u8 = 2;
const RUNS: u8 = 3;
const DICTIONARY: u8 = 4;

type Entry<'a> = (usize, &'a [u8]);

pub(super) fn size(n: usize) -> usize {
    (usize::BITS - n.leading_zeros()).max(1).div_ceil(7) as usize
}

fn var(out: &mut Vec<u8>, n: usize) -> Result<(), Error> {
    write_varint(out, u32::try_from(n).map_err(|_| Error::Limit)?);
    Ok(())
}

fn string(out: &mut Vec<u8>, value: &[u8]) -> Result<(), Error> {
    var(out, value.len())?;
    out.extend_from_slice(value);
    Ok(())
}

fn runs<'a, 'b>(rows: &'b [Entry<'a>]) -> impl Iterator<Item = &'b [Entry<'a>]> {
    rows.chunk_by(|a, b| a.1 == b.1)
}

// Charge references at their expanded size before any per-record copies.
// Apply the same bound while writing so oversized batches split normally.
pub(super) const fn charge(remaining: &mut u64, len: usize) -> Result<(), Error> {
    if *remaining < len as u64 {
        return Err(Error::Limit);
    }
    *remaining -= len as u64;
    Ok(())
}

pub(super) fn write_core(
    out: &mut Vec<u8>,
    rows: &[&Record],
    remaining: &mut u64,
) -> Result<(), Error> {
    charge(remaining, 12 * rows.len())?;
    let mut values = Vec::with_capacity(rows.len());
    for column in 0..3 {
        values.clear();
        values.extend(rows.iter().enumerate().map(|(i, r)| {
            (
                i,
                match column {
                    0 => r.namespace.as_bytes(),
                    1 => r.id.as_bytes(),
                    _ => r.text.as_bytes(),
                },
            )
        }));
        // Within one namespace keys are unique. Comparing lengths is
        // enough for IDs and avoids building a throwaway hash table.
        let unique = column == 1 && rows.iter().all(|r| r.namespace == rows[0].namespace);
        write(out, &values, remaining, unique)?;
    }

    Ok(())
}

pub(super) fn write(
    out: &mut Vec<u8>,
    rows: &[Entry<'_>],
    remaining: &mut u64,
    unique: bool,
) -> Result<(), Error> {
    let first = rows.first().ok_or(Error::Invalid)?.1;
    let mut fixed = true;
    let mut constant = !unique;
    let mut plain = 0;
    for &(_, value) in rows {
        charge(remaining, value.len())?;
        plain += size(value.len()) + value.len();
        fixed &= value.len() == first.len();
        constant = constant && value == first;
    }
    if constant {
        out.push(CONSTANT);
        return string(out, first);
    }
    let (mut mode, mut best) = if fixed {
        (FIXED, size(first.len()) + rows.len() * first.len())
    } else {
        (PLAIN, plain)
    };
    if !unique {
        let mut cost = 0;
        for run in runs(rows) {
            let len = run[0].1.len();
            cost += size(run.len()) + size(len) + len;
            if cost >= best {
                break;
            }
        }
        if cost < best {
            mode = RUNS;
            best = cost;
        }
    }
    // Each dictionary reference costs at least one byte. Stop building a
    // losing dictionary as soon as even that lower bound exceeds the winner.
    if !unique && best > rows.len() {
        let mut map = HashMap::new();
        let mut values = Vec::new();
        let mut ordinals = Vec::new();
        let mut bytes = rows.len();
        for &(_, value) in rows {
            let id = *map.entry(value).or_insert_with(|| {
                bytes += size(value.len()) + value.len();
                values.push(value);
                values.len() - 1
            });
            bytes += size(id) - 1;
            if bytes + size(values.len()) >= best {
                break;
            }
            ordinals.push(id);
        }
        if ordinals.len() == rows.len() {
            out.push(DICTIONARY);
            var(out, values.len())?;
            for value in values {
                string(out, value)?;
            }
            for id in ordinals {
                var(out, id)?;
            }
            return Ok(());
        }
    }
    out.push(mode);
    match mode {
        RUNS => {
            for run in runs(rows) {
                var(out, run.len())?;
                string(out, run[0].1)?;
            }
        }
        FIXED => {
            var(out, first.len())?;
            for &(_, value) in rows {
                out.extend_from_slice(value);
            }
        }
        _ => {
            for &(_, value) in rows {
                string(out, value)?;
            }
        }
    }
    Ok(())
}

pub(super) fn presence(out: &mut Vec<u8>, rows: &[Entry<'_>], count: usize) -> Result<(), Error> {
    put(out, rows.len())?;
    if rows.len() == count {
        return Ok(());
    }
    let start = out.len();
    out.push(0);
    let mut last = 0;
    for &(row, _) in rows {
        var(out, row - last)?;
        last = row;
    }
    if out.len() - start - 1 > count.div_ceil(8) {
        out.truncate(start);
        out.push(1);
        out.resize(start + 1 + count.div_ceil(8), 0);
        for &(row, _) in rows {
            out[start + 1 + row / 8] |= 1 << (row % 8);
        }
    }
    Ok(())
}

impl<'a> Input<'a> {
    pub(super) fn fields(
        &mut self,
        count: usize,
        mut remaining: u64,
        out: &mut [Record],
        index: impl Fn(usize) -> Option<usize>,
        columns: Columns<'_>,
    ) -> Result<(), Error> {
        let mut positions = Vec::new();
        let mut previous = None;
        let fields = self.size()?;
        if fields > count * 256 {
            return Err(Error::Invalid);
        }
        for _ in 0..fields {
            let k = self.text()?;
            if !(1..=256).contains(&k.len())
                || matches!(k, "time" | "text")
                || previous.is_some_and(|p| p >= k)
            {
                return Err(Error::Invalid);
            }
            previous = Some(k);
            let n = self.size()?;
            self.presence(n, count, &mut positions)?;
            let keep = columns.needed(k);
            charge(&mut remaining, (k.len() + 8) * n)?;
            self.values(n, &mut remaining, |j, value| {
                let i = if n == count { j } else { positions[j] };
                if keep && let Some(target) = index(i) {
                    let row = out.get_mut(target).ok_or(Error::Invalid)?;
                    if row.fields.len() >= 256 {
                        return Err(Error::Limit);
                    }
                    row.fields.insert(k.into(), value.into());
                }
                Ok(())
            })?;
        }
        if remaining != 0 {
            return Err(Error::Invalid);
        }
        Ok(())
    }
    fn var(&mut self) -> Result<usize, Error> {
        let mut pos = 0;
        let n = read_varint(self.0, &mut pos)? as usize;
        // Cached row offsets recover a prefix from its canonical width.
        if pos != size(n) {
            return Err(Error::Invalid);
        }
        self.0 = &self.0[pos..];
        Ok(n)
    }
    pub(super) fn compact_text(&mut self, width: Option<usize>) -> Result<&'a str, Error> {
        let n = match width {
            Some(width) => width,
            None => self.var()?,
        };
        let (bytes, rest) = self.0.split_at_checked(n).ok_or(Error::Invalid)?;
        self.0 = rest;
        std::str::from_utf8(bytes).map_err(|_| Error::Invalid)
    }
    // The caller supplies the expected cardinality, bounded by ROWS.
    pub(super) fn values(
        &mut self,
        n: usize,
        remaining: &mut u64,
        mut emit: impl FnMut(usize, &'a str) -> Result<(), Error>,
    ) -> Result<Option<usize>, Error> {
        let mut send = |i, value: &'a str| {
            charge(remaining, value.len())?;
            emit(i, value)
        };
        let [mode] = self.fixed()?;
        match mode {
            PLAIN | FIXED => {
                let width = if mode == FIXED {
                    Some(self.var()?)
                } else {
                    None
                };
                for i in 0..n {
                    send(i, self.compact_text(width)?)?;
                }
                return Ok(width);
            }
            CONSTANT => {
                let text = self.compact_text(None)?;
                for i in 0..n {
                    send(i, text)?;
                }
            }
            RUNS => {
                let mut start = 0;
                while start < n {
                    let len = self.var()?;
                    if len == 0 || len > n - start {
                        return Err(Error::Invalid);
                    }
                    let value = self.compact_text(None)?;
                    for i in start..start + len {
                        send(i, value)?;
                    }
                    start += len;
                }
            }
            DICTIONARY => {
                let distinct = self.var()?;
                if !(1..=n).contains(&distinct) {
                    return Err(Error::Invalid);
                }
                let mut values = Vec::with_capacity(distinct);
                for _ in 0..distinct {
                    values.push(self.compact_text(None)?);
                }
                for i in 0..n {
                    send(i, values.get(self.var()?).ok_or(Error::Invalid)?)?;
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(None)
    }
    pub(super) fn presence(
        &mut self,
        n: usize,
        count: usize,
        positions: &mut Vec<usize>,
    ) -> Result<(), Error> {
        positions.clear();
        if !(1..=count).contains(&n) {
            return Err(Error::Invalid);
        }
        if n == count {
            return Ok(());
        }
        match self.fixed()? {
            [0] => {
                let mut row = 0;
                for i in 0..n {
                    let delta = self.var()?;
                    if (i > 0 && delta == 0) || delta >= count - row {
                        return Err(Error::Invalid);
                    }
                    row += delta;
                    positions.push(row);
                }
            }
            [1] => {
                let (mask, rest) = self
                    .0
                    .split_at_checked(count.div_ceil(8))
                    .ok_or(Error::Invalid)?;
                self.0 = rest;
                for (i, &byte) in mask.iter().enumerate() {
                    let mut bits = byte;
                    while bits != 0 {
                        let row = i * 8 + bits.trailing_zeros() as usize;
                        if row >= count {
                            return Err(Error::Invalid);
                        }
                        positions.push(row);
                        bits &= bits - 1;
                    }
                }
                if positions.len() != n {
                    return Err(Error::Invalid);
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_modes_are_sized_and_borrowed() -> Result<(), Error> {
        let a = "🦀alpha".as_bytes();
        let b = "βeta".as_bytes();
        let cases: &[(u8, &[&[u8]])] = &[
            (PLAIN, &[a, b, b""]),
            (FIXED, &[b"A001", b"b002", b"0003"]),
            (CONSTANT, &[b"", b"", b""]),
            (RUNS, &[a, a, a, a, b, b, b, b]),
            (DICTIONARY, &[a, b, a, b, a, b, a, b]),
        ];
        for &(mode, values) in cases {
            let rows = values.iter().copied().enumerate().collect::<Vec<_>>();
            let mut data = Vec::new();
            let mut remaining = 1 << 20;
            write(&mut data, &rows, &mut remaining, false)?;
            assert_eq!(data[0], mode);
            let mut input = Input(&data);
            let mut budget = (1 << 20) - remaining;
            input.values(rows.len(), &mut budget, |i, v| {
                assert_eq!(v.as_bytes(), values[i]);
                Ok(())
            })?;
            assert_eq!(input.0, b"");
            assert_eq!(budget, 0);
            for n in 0..data.len() {
                let mut budget = 1 << 20;
                assert!(
                    Input(&data[..n])
                        .values(rows.len(), &mut budget, |_, _| Ok(()))
                        .is_err()
                );
            }
        }
        Ok(())
    }
    #[test]
    fn malformed_strings_and_ordinals_fail() {
        let invalid: &[&[u8]] = &[
            &[8],
            &[FIXED, 1, 0xff, 0],
            &[PLAIN, 0x80, 0, 0],
            &[CONSTANT, 0xff, 0xff, 0xff, 0xff, 0x1f],
            &[RUNS, 0, 0],
            &[RUNS, 3, 0],
            &[DICTIONARY, 0],
            &[DICTIONARY, 3, 0, 0, 0, 1, 2],
            &[DICTIONARY, 1, 1, b'a', 0, 1],
        ];
        for &bytes in invalid {
            let mut budget = 1 << 20;
            assert!(
                Input(bytes).values(2, &mut budget, |_, _| Ok(())).is_err(),
                "{bytes:?}"
            );
        }
        let mut budget = 1;
        assert_eq!(
            Input(&[CONSTANT, 1, b'x']).values(2, &mut budget, |_, _| Ok(())),
            Err(Error::Limit)
        );
        for bytes in [
            &[0, 0, 0][..],
            &[0, 2, 1],
            &[1, 1],
            &[1, 0b1001],
            &[2, 0, 1],
        ] {
            assert!(Input(bytes).presence(2, 3, &mut Vec::new()).is_err());
        }
    }
}
