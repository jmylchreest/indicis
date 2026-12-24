//! Isolated reference for resident-soak-v1 exact lookups.
use indicis::{
    Changes, Database, Engine, FileStore, Options, Record, Request, ResidentOptions, Weights,
};
use std::{error::Error, fs, path::Path, time::Instant};
use tantivy::{
    Index, IndexWriter, TantivyDocument, Term,
    collector::{Count, TopDocs},
    doc,
    query::TermQuery,
    schema::*,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
fn bytes(path: &Path) -> Result<u64> {
    let mut sum = 0;
    for entry in fs::read_dir(path)? {
        let file = entry?;
        sum += if file.file_type()?.is_dir() {
            bytes(&file.path())?
        } else {
            file.metadata()?.len()
        };
    }
    Ok(sum)
}
fn token(i: usize) -> String {
    format!("client{i:07}")
}
fn row(i: usize) -> Record {
    Record::new(
        "n",
        i.to_string(),
        format!("lookup {} generation0000000", token(i)),
    )
}
fn sample(
    n: usize,
    reps: usize,
    mut search: impl FnMut(&str) -> Result<(usize, Vec<String>)>,
) -> Result<()> {
    let mut times = vec![];
    for j in 0..=reps {
        let i = (j * 97) % n;
        let name = token(i);
        let start = Instant::now();
        let got = search(&name)?;
        let ns = start.elapsed().as_nanos();
        assert_eq!(got, (1, vec![i.to_string()]));
        if j > 0 {
            times.push(ns)
        }
    }
    times.sort_unstable();
    println!(
        "warm_ns {} {}",
        times[(reps - 1) / 2],
        times[(95 * reps).div_ceil(100) - 1]
    );
    Ok(())
}
fn compare(n: usize, reps: usize, mode: &str) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    let rows: Vec<_> = (0..n).map(row).collect();
    let start = Instant::now();
    if mode == "tantivy" {
        let mut schema = Schema::builder();
        let id = schema.add_text_field("id", STRING | STORED);
        let text = schema.add_text_field("text", TEXT);
        let index = Index::create_in_dir(path, schema.build())?;
        let mut writer: IndexWriter = index.writer_with_num_threads(1, 50_000_000)?;
        for r in rows {
            writer.add_document(doc!(id=>r.id,text=>r.text))?;
        }
        writer.commit()?;
        drop(writer);
        drop(index);
        println!("build_us {}", start.elapsed().as_micros());
        let start = Instant::now();
        let index = Index::open_in_dir(path)?;
        let reader = index.reader()?;
        println!("open_us {}", start.elapsed().as_micros());
        let search = |s: &str| -> Result<_> {
            let searcher = reader.searcher();
            let q = TermQuery::new(Term::from_field_text(text, s), IndexRecordOption::WithFreqs);
            let (count, docs) =
                searcher.search(&q, &(Count, TopDocs::with_limit(20).order_by_score()))?;
            let mut ids = vec![];
            for (_, addr) in docs {
                let d: TantivyDocument = searcher.doc(addr)?;
                ids.push(
                    d.get_first(id)
                        .and_then(|v| v.as_str())
                        .ok_or("missing id")?
                        .to_owned(),
                );
            }
            Ok((count, ids))
        };
        sample(n, reps, search)?;
        let mut writer: IndexWriter = index.writer_with_num_threads(1, 50_000_000)?;
        let start = Instant::now();
        writer.delete_term(Term::from_field_text(id, "0"));
        writer.add_document(doc!(id=>"0",text=>"replacement"))?;
        writer.commit()?;
        reader.reload()?;
        println!("edit_us {}", start.elapsed().as_micros());
        assert_eq!(search(&token(0))?.0, 0);
        let start = Instant::now();
        let ids = index.searchable_segment_ids()?;
        if ids.len() > 1 {
            writer.merge(&ids).wait()?;
        }
        reader.reload()?;
        println!("compact_us {}", start.elapsed().as_micros());
        assert_eq!(search("replacement")?, (1, vec![String::from("0")]));
    } else {
        let weights = match mode {
            "identifier" => serde_json::from_str(
                r#"{"policy":{"text":{"kind":"text","analyzer":"identifier-1"}}}"#,
            )?,
            "scan" | "trigram" => Weights::default(),
            _ => return Err("expected scan, trigram, identifier or tantivy".into()),
        };
        drop(Database::import(
            FileStore::open(path)?,
            weights,
            Options::default(),
            rows,
        )?);
        println!("build_us {}", start.elapsed().as_micros());
        let start = Instant::now();
        let mut db = Database::open(FileStore::open(path)?, Options::default())?;
        let view = db.resident(|_, _| true)?;
        let mut view = match mode {
            "scan" => view,
            _ => view.configured(ResidentOptions {
                engines: vec![Engine::Trigram],
                trigram_fields: Vec::new(),
                prepare: mode == "identifier",
                budget: 64 << 20,
            })?,
        };
        println!("open_us {}", start.elapsed().as_micros());
        sample(n, reps, |s| {
            let mut q = Request::literal(s);
            q.limit = 20;
            let r = view.search(&q)?;
            Ok((r.total, r.hits.into_iter().map(|h| h.id).collect()))
        })?;
        let start = Instant::now();
        let generation = db.commit(
            1,
            Changes {
                records: vec![Record::new("n", "0", "replacement")],
                delete: vec![],
            },
        )?;
        db.refresh(&mut view, |_, _| true)?;
        println!("edit_us {}", start.elapsed().as_micros());
        assert_eq!(view.search(&Request::literal(&token(0)))?.total, 0);
        let start = Instant::now();
        db.compact(generation)?;
        db.refresh(&mut view, |_, _| true)?;
        println!("compact_us {}", start.elapsed().as_micros());
        let r = view.search(&Request::literal("replacement"))?;
        assert_eq!(r.total, 1);
        assert_eq!(r.hits[0].id, "0");
    }
    println!("bytes {}", bytes(path)?);
    Ok(())
}
mod judgements;
fn main() -> Result<()> {
    if let Some(path) = std::env::var_os("INDICIS_JUDGEMENTS") {
        return judgements::run(path.to_str().ok_or("path")?);
    }
    compare(5000, 100, &std::env::args().nth(1).ok_or("mode")?)
}
#[test]
fn exact_and_replacement() -> Result<()> {
    for mode in ["scan", "trigram", "identifier", "tantivy"] {
        compare(128, 3, mode)?;
    }
    Ok(())
}
