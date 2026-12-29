//! Import runs keep only bounded routing keys in the merge heap. A record
//! payload crosses each merge as opaque bytes and is parsed only if it wins.
use super::{Error, Run, Spill, io, rewind, writer};
use crate::Record;
use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    io::{BufRead, Read, Write},
    path::Path,
};
use zeroize::Zeroizing;

const FAN_IN: usize = 16;
const BUFFER: usize = 8 << 20;
type Key = (u64, String, String, Reverse<u64>);
type Frame = (Key, Zeroizing<Vec<u8>>);
type Head = Reverse<(Key, usize, u64)>;

fn write_header(out: &mut impl Write, key: &Key, length: u64) -> Result<(), Error> {
    let (bits, ns, id, Reverse(seq)) = key;
    out.write_all(&bits.to_le_bytes()).map_err(io)?;
    out.write_all(&seq.to_le_bytes()).map_err(io)?;
    out.write_all(&length.to_le_bytes()).map_err(io)?;
    for part in [ns, id] {
        let n = u16::try_from(part.len()).map_err(|_| Error::Limit)?;
        out.write_all(&n.to_le_bytes()).map_err(io)?;
        out.write_all(part.as_bytes()).map_err(io)?;
    }
    Ok(())
}

fn fixed<const N: usize>(source: &mut impl Read) -> Result<[u8; N], Error> {
    let mut data = [0; N];
    source.read_exact(&mut data).map_err(io)?;
    Ok(data)
}

fn string(source: &mut impl Read, limit: usize) -> Result<String, Error> {
    let n = usize::from(u16::from_le_bytes(fixed(source)?));
    if !(1..=limit).contains(&n) {
        return Err(Error::Unavailable);
    }
    let mut data = vec![0; n];
    source.read_exact(&mut data).map_err(io)?;
    String::from_utf8(data).map_err(|_| Error::Unavailable)
}

#[derive(Default)]
struct Merge {
    runs: Vec<Run>,
    heap: BinaryHeap<Head>,
}

impl Merge {
    fn open(files: Vec<Spill>) -> Result<Self, Error> {
        let mut merge = Self::default();
        for (slot, file) in files.into_iter().enumerate() {
            merge.runs.push(Run::new(file));
            merge.advance(slot)?;
        }
        Ok(merge)
    }
    fn advance(&mut self, slot: usize) -> Result<(), Error> {
        let run = &mut self.runs[slot];
        let source = &mut run.source;
        if run.remaining == 0 {
            return if source.fill_buf().map_err(io)?.is_empty() {
                Ok(())
            } else {
                Err(Error::Unavailable)
            };
        }
        run.remaining -= 1;
        let bits = u64::from_le_bytes(fixed(source)?);
        let seq = u64::from_le_bytes(fixed(source)?);
        let len = u64::from_le_bytes(fixed(source)?);
        let key = (
            bits,
            string(source, 256)?,
            string(source, 1024)?,
            Reverse(seq),
        );
        self.heap.push(Reverse((key, slot, len)));
        Ok(())
    }
    // Never allocate from an untrusted length. Both forwarding and final
    // decoding consume exactly one frame before reading the next key.
    fn transfer(&mut self, slot: usize, len: u64, out: &mut impl Write) -> Result<(), Error> {
        let source = &mut self.runs[slot].source;
        // io::copy can flush the buffered file for every short frame.
        // Forward slices of the existing read buffer instead.
        let mut left = usize::try_from(len).map_err(|_| Error::Unavailable)?;
        while left != 0 {
            let chunk = source.fill_buf().map_err(io)?;
            let n = left.min(chunk.len());
            if n == 0 {
                return Err(Error::Unavailable);
            }
            out.write_all(&chunk[..n]).map_err(io)?;
            source.consume(n);
            left -= n;
        }
        self.advance(slot)
    }
}

pub struct Frames<'a> {
    dir: &'a Path,
    cancel: &'a dyn Fn() -> bool,
    buffer: Vec<Frame>,
    bytes: usize,
    max_payload: u64,
    limit: usize,
    levels: Vec<Vec<Spill>>,
}

impl<'a> Frames<'a> {
    pub(crate) const fn new(dir: &'a Path, cancel: &'a dyn Fn() -> bool) -> Self {
        Self::bounded(dir, cancel, BUFFER)
    }
    pub(crate) const fn bounded(dir: &'a Path, cancel: &'a dyn Fn() -> bool, limit: usize) -> Self {
        Self {
            dir,
            limit,
            cancel,
            buffer: Vec::new(),
            bytes: 0,
            max_payload: 0,
            levels: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, bits: u64, seq: u64, row: &Record) -> Result<(), Error> {
        let data = row.encode_frame()?;
        let key = (bits, row.namespace.clone(), row.id.clone(), Reverse(seq));
        self.max_payload = self.max_payload.max(data.len() as u64);
        self.bytes += size_of::<Frame>() + key.1.len() + key.2.len() + data.capacity();
        self.buffer.push((key, data));
        if self.bytes >= self.limit {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Error> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        self.buffer.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let count = self.buffer.len();
        let mut out = writer(self.dir)?;
        for (i, (key, data)) in self.buffer.drain(..).enumerate() {
            if i % 1024 == 0 && (self.cancel)() {
                return Err(Error::Cancelled);
            }
            write_header(&mut out, &key, data.len() as u64)?;
            out.write_all(&data).map_err(io)?;
        }
        self.bytes = 0;
        let mut file = rewind(out, count)?;
        #[cfg(test)]
        observe(&file, false);
        let mut level = 0;
        loop {
            if self.levels.len() == level {
                self.levels.push(Vec::new());
            }
            let tier = &mut self.levels[level];
            if tier.len() < FAN_IN {
                tier.push(file);
                return Ok(());
            }
            let files = std::mem::replace(tier, vec![file]);
            file = self.merge(files)?;
            level += 1;
        }
    }

    fn merge(&self, files: Vec<Spill>) -> Result<Spill, Error> {
        let mut runs = Merge::open(files)?;
        let mut out = writer(self.dir)?;
        let mut count = 0usize;
        while let Some(Reverse((key, slot, len))) = runs.heap.pop() {
            if count % 1024 == 0 && (self.cancel)() {
                return Err(Error::Cancelled);
            }
            write_header(&mut out, &key, len)?;
            runs.transfer(slot, len, &mut out)?;
            count = count.checked_add(1).ok_or(Error::Limit)?;
        }
        let file = rewind(out, count)?;
        #[cfg(test)]
        observe(&file, true);
        Ok(file)
    }

    // Repacking sees unique keys and can keep an entire small range off disk.
    pub(crate) fn ordered_unique(
        mut self,
    ) -> Result<impl Iterator<Item = Result<(u64, Record), Error>> + 'a, Error> {
        let mut memory = Vec::new();
        if self.levels.is_empty() {
            memory = std::mem::take(&mut self.buffer);
            memory.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        }
        let cancel = self.cancel;
        let rows = memory.into_iter().map(move |((bits, ..), bytes)| {
            if cancel() {
                return Err(Error::Cancelled);
            }
            Ok((bits.reverse_bits(), Record::decode_frame(&bytes)?))
        });
        Ok(rows.chain(self.finish()?))
    }

    pub(crate) fn finish(
        mut self,
    ) -> Result<impl Iterator<Item = Result<(u64, Record), Error>> + 'a, Error> {
        self.flush()?;
        // Collapse small tiers first. Stream the final fan-in straight into
        // the consumer, including when the run count is an exact power of 16.
        let mut files = Vec::new();
        for tier in std::mem::take(&mut self.levels) {
            if files.len() + tier.len() > FAN_IN && files.len() > 1 {
                files = vec![self.merge(files)?];
            }
            if files.len() + tier.len() > FAN_IN {
                files.push(self.merge(tier)?);
            } else {
                files.extend(tier);
            }
        }
        let mut runs = Merge::open(files)?;
        let mut previous = None;
        let mut payload = Zeroizing::new(Vec::new());
        let cancel = self.cancel;
        let max_payload = self.max_payload;
        let mut scanned = 0usize;
        let mut next = move || -> Result<Option<(u64, Record)>, Error> {
            while let Some(Reverse(((bits, ns, id, _), slot, len))) = runs.heap.pop() {
                if scanned % 1024 == 0 && cancel() {
                    return Err(Error::Cancelled);
                }
                scanned = scanned.wrapping_add(1);
                if len == 0 || len > max_payload {
                    return Err(Error::Unavailable);
                }
                let key = (ns, id);
                if previous.as_ref() == Some(&key) {
                    runs.transfer(slot, len, &mut std::io::sink())?;
                    continue;
                }
                payload.clear();
                runs.transfer(slot, len, &mut *payload)?;
                let row = Record::decode_frame(&payload).map_err(|_| Error::Unavailable)?;
                if row.namespace != key.0 || row.id != key.1 {
                    return Err(Error::Unavailable);
                }
                previous = Some(key);
                return Ok(Some((bits.reverse_bits(), row)));
            }
            Ok(None)
        };
        let mut done = false;
        Ok(std::iter::from_fn(move || {
            if done {
                return None;
            }
            let item = next();
            done = !matches!(item, Ok(Some(_)));
            item.transpose()
        }))
    }
}

#[cfg(test)]
#[derive(Default, Debug)]
pub struct Scratch {
    pub runs: usize,
    pub merges: usize,
    pub initial_bytes: u64,
    pub merged_bytes: u64,
    pub merged_rows: usize,
    pub peak_bytes: u64,
}

#[cfg(test)]
thread_local! {
    pub static SCRATCH: std::cell::RefCell<Scratch> = std::cell::RefCell::default();
}

#[cfg(test)]
fn observe(file: &Spill, merged: bool) {
    let len = file.file.metadata().expect("scratch length").len();
    SCRATCH.with_borrow_mut(|s| {
        // Intermediate runs preserve every frame byte. Inputs remain live
        // until rewind, then the output replaces them byte for byte.
        s.peak_bytes = s.peak_bytes.max(s.initial_bytes + len);
        if merged {
            s.merges += 1;
            s.merged_bytes += len;
            s.merged_rows += file.count;
        } else {
            s.runs += 1;
            s.initial_bytes += len;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn last_wins_through_multiple_tiers() -> Result<(), Error> {
        let tmp = tempfile::tempdir().expect("scratch");
        let mut frames = Frames::new(tmp.path(), &|| false);
        let mut oracle = std::collections::BTreeMap::new();
        for n in 0..300_u64 {
            let ns = format!("ns{}", n % 3);
            let id = format!("key{}", n % 19);
            let text = format!("v{n}");
            let bits = n % 19;
            oracle.insert((bits, ns.clone(), id.clone()), text.clone());
            frames.push(bits, n, &Record::new(ns, id, text))?;
            frames.flush()?;
            assert!(frames.levels.iter().all(|tier| tier.len() <= FAN_IN));
        }
        assert!(frames.levels.len() >= 3);
        let mut rows = frames.finish()?;
        for ((bits, ns, id), text) in oracle {
            let (route, row) = rows.next().expect("winner")?;
            assert_eq!(route, bits.reverse_bits());
            assert_eq!((&row.namespace, &row.id, &row.text), (&ns, &id, &text));
        }
        assert!(rows.next().is_none());
        Ok(())
    }

    #[test]
    fn reject_damaged_frames() -> Result<(), Error> {
        for length in [0, 20, u64::MAX] {
            let tmp = tempfile::tempdir().expect("scratch");
            let mut out = writer(tmp.path())?;
            write_header(&mut out, &(0, "n".into(), "a".into(), Reverse(1)), length)?;
            out.write_all(b"{}").expect("write");
            let mut frames = Frames::new(tmp.path(), &|| false);
            frames.max_payload = 20;
            frames.levels.push(vec![rewind(out, 1)?]);
            let mut rows = frames.finish()?;
            assert!(matches!(rows.next(), Some(Err(Error::Unavailable))));
            assert!(rows.next().is_none());
        }
        Ok(())
    }

    #[test]
    fn cancelled_merge_and_final_read_release_scratch() -> Result<(), Error> {
        let tmp = tempfile::tempdir().expect("scratch");
        let stop = Cell::new(false);
        let cancelled = || stop.get();
        let row = Record::new("n", "k", "v");
        {
            let mut frames = Frames::new(tmp.path(), &cancelled);
            for n in 0..FAN_IN as u64 {
                frames.push(0, n, &row)?;
                frames.flush()?;
            }
            let files = frames.levels.pop().expect("tier");
            stop.set(true);
            assert!(matches!(frames.merge(files), Err(Error::Cancelled)));
        }
        stop.set(false);
        let mut frames = Frames::new(tmp.path(), &cancelled);
        frames.push(0, 1, &row)?;
        let mut rows = frames.finish()?;
        stop.set(true);
        assert!(matches!(rows.next(), Some(Err(Error::Cancelled))));
        assert!(rows.next().is_none());
        drop(rows);
        assert_eq!(tmp.path().read_dir().expect("scratch").count(), 0);
        Ok(())
    }
}
