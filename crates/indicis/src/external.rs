//! Generic JSON sorts use two-way carry merges. Stream imports use
//! length-delimited records with a bounded multiway merge.
#[cfg(feature = "durable")]
pub mod frames;
use crate::Error;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::File,
    io::{BufRead, BufReader, BufWriter, Seek, Write},
    path::Path,
};

pub struct Sort<'a, T> {
    dir: &'a Path,
    levels: Vec<Option<Spill>>,
    buffer: Vec<T>,
    bytes: usize,
    limit: usize,
}

fn io(_: std::io::Error) -> Error {
    Error::Unavailable
}
// Runs use compact JSON with one physical newline per value. Keep the
// encoded head so intermediate merges need only compare and copy it.
struct Spill {
    file: File,
    count: usize,
}
struct Run {
    remaining: usize,
    source: BufReader<File>,
    line: Vec<u8>,
}
impl Run {
    fn new(Spill { file, count }: Spill) -> Self {
        Self {
            remaining: count,
            source: BufReader::with_capacity(65536, file),
            line: Vec::new(),
        }
    }
    fn next<T: DeserializeOwned>(&mut self) -> Result<Option<T>, Error> {
        self.line.clear();
        if self.source.read_until(b'\n', &mut self.line).map_err(io)? == 0 {
            return if self.remaining == 0 {
                Ok(None)
            } else {
                Err(Error::Unavailable)
            };
        }
        self.remaining = self.remaining.checked_sub(1).ok_or(Error::Unavailable)?;
        if self.line.last() != Some(&b'\n') {
            return Err(Error::Unavailable);
        }
        serde_json::from_slice(&self.line)
            .map(Some)
            .map_err(|_| Error::Unavailable)
    }
}
fn rows<T: DeserializeOwned>(file: Spill) -> impl Iterator<Item = Result<T, Error>> {
    let mut run = Run::new(file);
    let mut failed = false;
    std::iter::from_fn(move || {
        if failed {
            return None;
        }
        let item = run.next();
        failed = item.is_err();
        item.transpose()
    })
}

fn writer(dir: &Path) -> Result<BufWriter<File>, Error> {
    Ok(BufWriter::with_capacity(
        65536,
        tempfile::tempfile_in(dir).map_err(io)?,
    ))
}
fn rewind(mut output: BufWriter<File>, count: usize) -> Result<Spill, Error> {
    output.flush().map_err(io)?;
    let mut file = output.into_inner().map_err(|_| Error::Unavailable)?;
    file.rewind().map_err(io)?;
    Ok(Spill { file, count })
}

impl<'a, T: Serialize + DeserializeOwned + Ord> Sort<'a, T> {
    pub(crate) const fn new(dir: &'a Path) -> Self {
        Self {
            dir,
            levels: Vec::new(),
            buffer: Vec::new(),
            bytes: 0,
            limit: 8 << 20,
        }
    }
    pub(crate) const fn bounded(dir: &'a Path, limit: usize) -> Self {
        let mut sort = Self::new(dir);
        sort.limit = limit;
        sort
    }

    pub(crate) fn ordered(
        mut self,
    ) -> Result<impl Iterator<Item = Result<T, Error>> + use<T>, Error> {
        let mut memory = Vec::new();
        if self.levels.is_empty() {
            memory = std::mem::take(&mut self.buffer);
            memory.sort_unstable();
        }
        Ok(memory.into_iter().map(Ok).chain(self.finish()?))
    }
    // Discard only rows already beaten by k entries within this run.
    // Larger windows fall through to the same bounded external merge.
    pub(crate) fn push_top(
        &mut self,
        value: T,
        k: usize,
        heap: impl Fn(&T) -> usize,
    ) -> Result<(), Error> {
        if k == 0 {
            return Ok(());
        }
        if self.buffer.len() >= k.saturating_mul(2) {
            self.buffer.select_nth_unstable(k);
            self.buffer.truncate(k);
            self.bytes = self.buffer.iter().map(|v| heap(v) + size_of::<T>()).sum();
        }
        let size = heap(&value);
        self.push(value, size)
    }

    pub(crate) fn push(&mut self, value: T, heap: usize) -> Result<(), Error> {
        self.bytes = self
            .bytes
            .saturating_add(heap)
            .saturating_add(size_of::<T>());
        self.buffer.push(value);
        if self.bytes >= self.limit {
            self.flush()?;
        }
        Ok(())
    }
    fn file(&self, items: Vec<T>) -> Result<Spill, Error> {
        let count = items.len();
        let mut out = writer(self.dir)?;
        for item in items {
            serde_json::to_writer(&mut out, &item).map_err(|_| Error::Unavailable)?;
            out.write_all(b"\n").map_err(io)?;
        }
        rewind(out, count)
    }
    fn merge(&self, a: Spill, b: Spill) -> Result<Spill, Error> {
        let count = a.count.checked_add(b.count).ok_or(Error::Limit)?;
        let mut out = writer(self.dir)?;
        let mut left = Run::new(a);
        let mut right = Run::new(b);
        let mut left_head = left.next::<T>()?;
        let mut right_head = right.next::<T>()?;
        loop {
            let (head, run) = match (&left_head, &right_head) {
                (None, None) => break,
                (Some(l), Some(r)) if l <= r => (&mut left_head, &mut left),
                (_, Some(_)) => (&mut right_head, &mut right),
                _ => (&mut left_head, &mut left),
            };
            out.write_all(&run.line).map_err(io)?;
            *head = run.next()?;
        }
        rewind(out, count)
    }
    fn flush(&mut self) -> Result<(), Error> {
        self.buffer.sort_unstable();
        let items = std::mem::take(&mut self.buffer);
        let mut file = self.file(items)?;
        self.bytes = 0;
        let mut i = 0;
        while i < self.levels.len() {
            if let Some(other) = self.levels[i].take() {
                file = self.merge(other, file)?;
            } else {
                self.levels[i] = Some(file);
                return Ok(());
            }
            i += 1;
        }
        self.levels.push(Some(file));
        Ok(())
    }
    pub(crate) fn finish(
        mut self,
    ) -> Result<impl Iterator<Item = Result<T, Error>> + use<T>, Error> {
        if !self.buffer.is_empty() {
            self.flush()?;
        }
        let mut files = std::mem::take(&mut self.levels).into_iter().flatten();
        // Stream the largest run into the consumer. Materialising this last
        // merge doubles peak scratch for a full import.
        let largest = files.next_back();
        let mut out = files.next();
        for file in files {
            out = Some(self.merge(out.ok_or(Error::Invalid)?, file)?);
        }
        let mut left = out.into_iter().flat_map(rows::<T>).peekable();
        let mut right = largest.into_iter().flat_map(rows::<T>).peekable();
        Ok(std::iter::from_fn(move || {
            match (left.peek(), right.peek()) {
                (Some(Ok(x)), Some(Ok(y))) if x <= y => left.next(),
                (Some(Err(_)), _) => left.next(),
                (_, Some(_)) => right.next(),
                _ => left.next(),
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn spill_preserves_large_escaped_strings_and_duplicates() {
        let dir = tempfile::tempdir().expect("scratch");
        let mut expected = vec![
            "x\ny".repeat(32768),
            "\r".into(),
            "\\n".into(),
            String::new(),
            "é".into(),
        ];
        expected.extend((0..62).map(|n| format!("{}", n % 13)));
        for n in [0, 1, 2, 3, 4, 5, 31, 32, 33, 67] {
            let mut sort = Sort::bounded(dir.path(), 1);
            for s in &expected[..n] {
                sort.push(s.clone(), s.len()).expect("push");
            }
            let mut oracle = expected[..n].to_vec();
            oracle.sort();
            let result = sort
                .finish()
                .expect("merge")
                .collect::<Result<Vec<_>, _>>()
                .expect("read");
            assert_eq!(result, oracle);
        }
    }
    #[test]
    fn truncated_run_fails_even_if_last_number_parses() {
        let mut file = tempfile::tempfile().expect("run");
        file.write_all(b"12\n3").expect("write");
        file.rewind().expect("seek");
        let mut input = rows::<u32>(Spill { file, count: 2 });
        assert_eq!(input.next(), Some(Ok(12)));
        assert_eq!(input.next(), Some(Err(Error::Unavailable)));
        assert_eq!(input.next(), None);
        let file = tempfile::tempfile().expect("empty");
        assert_eq!(
            rows::<u32>(Spill { file, count: 1 }).next(),
            Some(Err(Error::Unavailable))
        );
    }
}
