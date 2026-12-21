//! Compare a direct ranked store with the pass-through provider, then measure
//! exact keyword filtering separately. All records and requests are synthetic.
use indicis::{
    Analyser, Database, Error, FileStore, Options, Record, Request, Storage, Weights,
    providers::{Objects, QueryParser, Terms},
};
use std::{fs, time::Instant};

fn measure(store: impl Storage, terms: Option<&Terms<Analyser>>) -> Result<(), Error> {
    let start = Instant::now();
    let mut rows = Vec::new();
    for i in 0..10_000 {
        let command = if i % 10 == 0 { "git" } else { "cargo" };
        let mut row = Record::new("docs", i.to_string(), format!("{command} log row{i}"));
        row.time = i;
        if let Some(t) = terms {
            t.index(&mut row)?;
        }
        rows.push(row);
    }
    let mut db = Database::import(store, Weights::default(), Options::default(), rows)?;
    let ingest = start.elapsed();
    let mut times = Vec::new();
    for i in 0..16 {
        let start = Instant::now();
        let mut query = if let Some(t) = terms {
            t.parse("git")?
        } else {
            Request::literal("git")
        };
        query.order = indicis::Order::Recent;
        query.limit = 10;
        let results = db.search(&query, |_, _| true)?;
        let elapsed = start.elapsed();
        assert_eq!(results.total, 1000);
        assert_eq!(results.hits.len(), 10);
        for (rank, hit) in results.hits.iter().enumerate() {
            assert_eq!(hit.id, (9990 - rank * 10).to_string());
        }
        if i != 0 {
            times.push(elapsed);
        }
    }
    times.sort_unstable();
    println!("ingest={ingest:?} query={:?}", times[7]);
    Ok(())
}
fn main() -> Result<(), Error> {
    let terms = Terms {
        field: "words-v1".into(),
        analyser: Analyser::Simple,
    };
    for round in 0..5 {
        for mode in [round % 2, 1 - round % 2, 2] {
            let dir = tempfile::tempdir().expect("private scratch");
            let store = FileStore::open(dir.path())?;
            print!("mode={mode} ");
            match mode {
                0 => measure(store, None)?,
                1 => measure(Objects::new(store), None)?,
                _ => measure(Objects::new(store), Some(&terms))?,
            }
            let bytes: u64 = fs::read_dir(dir.path())
                .expect("list")
                .map(|f| f.expect("file").metadata().expect("metadata").len())
                .sum();
            println!("bytes={bytes}");
        }
    }
    Ok(())
}
