//! Run with one JSON Changes object per line on stdin and optional JSON
//! Weights as the first argument. Uses a fresh temporary `FileStore`. Each
//! stdout line describes one successful commit. All times are microseconds.
//! Input decoding and final verification are outside the commit timer.
//! Create times include the file and directory syncs made by `FileStore`.
use indicis::{Changes, Database, Error, FileStore, Options, Storage, Weights};
use serde::Serialize;
use std::{
    cell::Cell,
    io::{self, BufRead},
    time::Instant,
};
use zeroize::Zeroizing;

#[derive(Default, Copy, Clone, Serialize)]
struct Stats {
    generation: u64,
    edits: usize,
    elapsed_us: u128,
    list_us: u128,
    read_us: u128,
    reads: usize,
    read_bytes: usize,
    blocks: usize,
    block_bytes: usize,
    block_us: u128,
    metadata_us: u128,
    root_us: u128,
    created_bytes: usize,
    collisions: usize,
}

struct Probe<'a> {
    files: FileStore,
    stats: &'a Cell<Stats>,
}

impl Storage for Probe<'_> {
    fn list(&self) -> Result<Vec<String>, Error> {
        let start = Instant::now();
        let names = self.files.list()?;
        let mut s = self.stats.get();
        s.list_us += start.elapsed().as_micros();
        self.stats.set(s);
        Ok(names)
    }
    fn get(&self, name: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        let start = Instant::now();
        let data = self.files.get(name)?;
        let mut s = self.stats.get();
        s.read_us += start.elapsed().as_micros();
        s.reads += 1;
        s.read_bytes += data.len();
        self.stats.set(s);
        Ok(data)
    }
    fn create(&mut self, name: &str, data: &[u8]) -> Result<(), Error> {
        let start = Instant::now();
        let result = self.files.create(name, data);
        let elapsed = start.elapsed().as_micros();
        let mut s = self.stats.get();
        if name.starts_with("block-") {
            s.block_us += elapsed;
            if result.is_ok() {
                s.blocks += 1;
                s.block_bytes += data.len();
            }
        } else if name.starts_with("commit-") {
            s.root_us += elapsed;
        } else {
            s.metadata_us += elapsed;
        }
        if result.is_ok() {
            s.created_bytes += data.len();
        }
        if result == Err(Error::AlreadyExists) {
            s.collisions += 1;
        }
        self.stats.set(s);
        result
    }
    fn remove(&mut self, name: &str) -> Result<(), Error> {
        self.files.remove(name)
    }
    fn leased_generations(&self) -> Result<Vec<u64>, Error> {
        self.files.leased_generations()
    }
}

fn main() -> Result<(), Error> {
    let weights: Weights = std::env::args()
        .nth(1)
        .map(|s| serde_json::from_str(&s))
        .transpose()
        .map_err(|_| Error::Invalid)?
        .unwrap_or_default();
    let dir = tempfile::tempdir().map_err(|_| Error::Unavailable)?;
    let stats = Cell::default();
    let store = Probe {
        files: FileStore::open(dir.path())?,
        stats: &stats,
    };
    let mut db = Database::create(store, weights, Options::default())?;
    let mut generation = db.publish_directory(1)?;
    for line in io::stdin().lock().lines() {
        let line = line.map_err(|_| Error::Unavailable)?;
        let changes: Changes = serde_json::from_str(&line).map_err(|_| Error::Invalid)?;
        let edits = changes.records.len() + changes.delete.len();
        stats.set(Stats::default());
        let start = Instant::now();
        generation = db.commit(generation, changes)?;
        let s = Stats {
            generation,
            edits,
            elapsed_us: start.elapsed().as_micros(),
            ..stats.get()
        };
        println!("{}", serde_json::to_string(&s).map_err(|_| Error::Invalid)?);
    }
    eprintln!("verified {} records", db.verify()?);
    Ok(())
}
