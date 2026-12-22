//! Shared with the standalone Bleve test. Compare IDs and totals independently of ranking.
use indicis::{
    Changes, Database, Engine, FileStore, Key, Options, Record, Request, ResidentOptions, Weights,
};
use serde::Deserialize;
use std::{collections::BTreeMap, error::Error};
use tantivy::{
    Index, IndexWriter, TantivyDocument, Term,
    collector::{Count, TopDocs},
    doc,
    query::TermQuery,
    schema::*,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Deserialize)]
struct Step {
    label: String,
    put: BTreeMap<String, String>,
    delete: Vec<String>,
    want: BTreeMap<String, Vec<String>>,
}

fn steps() -> Result<Vec<Step>> {
    let trace: Vec<Step> = serde_json::from_str(include_str!("../edits.json"))?;
    assert_eq!(trace.len(), 4);
    assert!(trace.iter().all(|s| s.want.len() == 5));
    Ok(trace)
}

#[test]
fn indicis_edits() -> Result<()> {
    for mode in ["scan", "trigram", "identifier"] {
        let dir = tempfile::tempdir()?;
        let weights = if mode == "identifier" {
            serde_json::from_str(
                r#"{"policy":{"text":{"kind":"text","analyzer":"identifier-1"}}}"#,
            )?
        } else {
            Weights::default()
        };
        let mut db = Database::import(
            FileStore::open(dir.path())?,
            weights,
            Options::default(),
            vec![],
        )?;
        let mut view = db.resident(|_, _| true)?;
        if mode != "scan" {
            view = view.configured(ResidentOptions {
                engines: vec![Engine::Trigram],
                prepare: mode == "identifier",
                budget: 64 << 20,
            })?;
        }
        let mut generation = 1;
        for step in steps()? {
            generation = db.commit(
                generation,
                Changes {
                    records: step
                        .put
                        .into_iter()
                        .map(|(id, text)| Record::new("symbols", id, text))
                        .collect(),
                    delete: step
                        .delete
                        .into_iter()
                        .map(|id| Key {
                            namespace: "symbols".into(),
                            id,
                        })
                        .collect(),
                },
            )?;
            db.refresh(&mut view, |_, _| true)?;
            for (term, want) in step.want {
                let result = view.search(&Request::literal(&term))?;
                let mut ids: Vec<_> = result.hits.into_iter().map(|h| h.id).collect();
                ids.sort_unstable();
                assert_eq!(
                    (result.total, ids),
                    (want.len(), want),
                    "{mode} {} {term}",
                    step.label
                );
            }
        }
    }
    Ok(())
}

#[test]
fn tantivy_edits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut schema = Schema::builder();
    let id = schema.add_text_field("id", STRING | STORED);
    let text = schema.add_text_field("text", TEXT);
    let index = Index::create_in_dir(dir.path(), schema.build())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 50_000_000)?;
    let reader = index.reader()?;
    for step in steps()? {
        // Tantivy adds documents without replacing earlier copies on the same key.
        for key in step.delete.iter().chain(step.put.keys()) {
            writer.delete_term(Term::from_field_text(id, key));
        }
        for (key, value) in step.put {
            writer.add_document(doc!(id=>key,text=>value))?;
        }
        writer.commit()?;
        reader.reload()?;
        let searcher = reader.searcher();
        for (term, want) in step.want {
            let query = TermQuery::new(
                Term::from_field_text(text, &term),
                IndexRecordOption::WithFreqs,
            );
            let (total, hits) =
                searcher.search(&query, &(Count, TopDocs::with_limit(20).order_by_score()))?;
            let mut ids = vec![];
            for (_, address) in hits {
                let row: TantivyDocument = searcher.doc(address)?;
                ids.push(
                    row.get_first(id)
                        .and_then(|v| v.as_str())
                        .ok_or("missing id")?
                        .to_owned(),
                );
            }
            ids.sort_unstable();
            assert_eq!((total, ids), (want.len(), want), "{} {term}", step.label);
        }
    }
    Ok(())
}
