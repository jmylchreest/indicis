//! Linux benchmark worker. The paired runner owns fixtures and comparisons.
use indicis::{
    Batch, Changes, CompactionBudget, Database, Diagnostics, FileStore, Options, Record, Request,
    Resident, ResidentOptions, Results, Selection, Weights,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{env, error::Error, fs, hint::black_box, time::Instant};

type Run<T> = Result<T, Box<dyn Error>>;

#[derive(Deserialize)]
struct Case {
    weights: Weights,
    options: ResidentOptions,
    selection: Selection,
    queries: Vec<Request>,
    samples: usize,
    durable: bool,
}

fn page(result: &Results) -> Value {
    let hits: Vec<_> = result
        .hits
        .iter()
        .map(|h| json!([h.namespace, h.id, h.frequency, h.score]))
        .collect();
    json!([result.total, result.unique, hits])
}

fn timed(n: usize, mut query: impl FnMut() -> Result<Results, indicis::Error>) -> Run<Vec<u128>> {
    let mut times = Vec::with_capacity(n);
    for _ in 0..n {
        let start = Instant::now();
        black_box(query()?);
        times.push(start.elapsed().as_nanos());
    }
    Ok(times)
}

fn durable(case: Case, rows: Vec<Record>) -> Run<Value> {
    let dir = tempfile::tempdir()?;
    let start = Instant::now();
    let mut db = Database::create(
        FileStore::open(dir.path())?,
        case.weights,
        Options::default(),
    )?;
    let seed = Changes {
        records: rows,
        ..Changes::default()
    };
    let mut generation = db.commit(1, seed)?;
    let build = start.elapsed().as_nanos();
    let mut edits = vec![];
    for i in 0..case.samples {
        let mut change = Changes::default();
        change
            .records
            .push(Record::new("mutable", i.to_string(), "updated"));
        let start = Instant::now();
        generation = db.commit(generation, change)?;
        edits.push(start.elapsed().as_nanos());
    }
    let start = Instant::now();
    let job = db
        .plan_compaction(CompactionBudget {
            buckets: 4,
            bytes: 8 << 20,
            force: true,
        })?
        .prepare(|_| false)?;
    db.publish_compaction(job)?;
    let compact = start.elapsed().as_nanos();
    drop(db);
    let start = Instant::now();
    let mut db = Database::open(FileStore::open(dir.path())?, Options::default())?;
    let reopen = start.elapsed().as_nanos();
    let q = &case.queries[0];
    let result = db.search(q, |_, _| true)?;
    let times = timed(case.samples, || db.search(q, |_, _| true))?;
    let mut bytes = 0;
    for entry in fs::read_dir(dir.path())? {
        bytes += entry?.metadata()?.len();
    }
    Ok(
        json!({"build":build,"edits":edits,"compact":compact,"reopen":reopen,"bytes":bytes,
        "results":[{"page":page(&result),"times":times}]}),
    )
}

fn resident(case: Case, rows: Vec<Record>) -> Run<Value> {
    let start = Instant::now();
    let view = Resident::from_batch(Batch {
        version: 1,
        records: rows,
        weights: case.weights,
        queries: vec![],
    })?
    .configured(case.options)?;
    let build = start.elapsed().as_nanos();
    let mut results = vec![];
    let mut bytes = 0;
    for q in case.queries {
        let mut stats = Diagnostics::default();
        let result = view.search_with(&q, &case.selection, Some(&mut stats))?;
        bytes = stats.index_bytes;
        let times = timed(case.samples, || view.search_with(&q, &case.selection, None))?;
        results.push(json!({"page":page(&result),"times":times,"engines":stats.engines,"visited":stats.rows_visited}));
    }
    Ok(json!({"build":build,"bytes":bytes,"results":results}))
}

fn main() -> Run<()> {
    let case: Case = serde_json::from_reader(std::io::stdin().lock())?;
    let rows = serde_json::from_slice(&fs::read(env::args_os().nth(1).ok_or("missing corpus")?)?)?;
    let report = if case.durable {
        durable(case, rows)?
    } else {
        resident(case, rows)?
    };
    println!("{report}");
    Ok(())
}
