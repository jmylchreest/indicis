//! Binary carry merge. At most one anonymous scratch file survives per
//! level, and each merge needs only its two current records.
use crate::Error;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Seek, Write},
    path::Path,
};

pub struct Sort<'a, T> {
    dir: &'a Path,
    levels: Vec<Option<File>>,
    buffer: Vec<T>,
    bytes: usize,
    limit: usize,
}

fn io(_: std::io::Error) -> Error {
    Error::Unavailable
}
fn rows<T: DeserializeOwned>(file: File) -> impl Iterator<Item = Result<T, Error>> {
    serde_json::Deserializer::from_reader(BufReader::with_capacity(65536, file))
        .into_iter::<T>()
        .map(|r| r.map_err(|_| Error::Unavailable))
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
    fn file(&self, items: impl Iterator<Item = Result<T, Error>>) -> Result<File, Error> {
        let mut out = BufWriter::with_capacity(65536, tempfile::tempfile_in(self.dir).map_err(io)?);
        for item in items {
            serde_json::to_writer(&mut out, &item?).map_err(|_| Error::Unavailable)?;
            out.write_all(b"\n").map_err(io)?;
        }
        out.flush().map_err(io)?;
        let mut file = out.into_inner().map_err(|_| Error::Unavailable)?;
        file.rewind().map_err(io)?;
        Ok(file)
    }
    fn merge(&self, a: File, b: File) -> Result<File, Error> {
        let mut left = rows::<T>(a).peekable();
        let mut right = rows::<T>(b).peekable();
        self.file(std::iter::from_fn(|| match (left.peek(), right.peek()) {
            (Some(Ok(x)), Some(Ok(y))) if x <= y => left.next(),
            (_, Some(_)) => right.next(),
            _ => left.next(),
        }))
    }
    fn flush(&mut self) -> Result<(), Error> {
        self.buffer.sort_unstable();
        let items = std::mem::take(&mut self.buffer);
        let mut file = self.file(items.into_iter().map(Ok))?;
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
        let mut out = files.next();
        for file in files {
            out = Some(self.merge(out.ok_or(Error::Invalid)?, file)?);
        }
        Ok(out.into_iter().flat_map(rows::<T>))
    }
}
