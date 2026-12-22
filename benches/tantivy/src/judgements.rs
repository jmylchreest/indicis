//! Optional local JSON input. Only aggregate relevance leaves this process.
use super::Result;
use serde_json::Value as Json;
use tantivy::{
    Index, IndexWriter, TantivyDocument, Term,
    collector::TopDocs,
    doc,
    query::{BooleanQuery, BoostQuery, Occur, Query, TermQuery},
    schema::*,
};

fn rank(index: &Reference, labels: &[Json]) -> Result<Vec<Option<usize>>> {
    let mut ranks = vec![];
    let searcher = index.index.reader()?.searcher();
    for label in labels {
        let mut parts: Vec<(Occur, Box<dyn Query>)> = vec![];
        for (field, boost) in index.fields {
            let mut tokenizer = index.index.tokenizer_for_field(field)?;
            let mut stream =
                tokenizer.token_stream(label["query"].as_str().ok_or("missing query")?);
            while stream.advance() {
                let term = Term::from_field_text(field, &stream.token().text);
                parts.push((
                    Occur::Should,
                    Box::new(BoostQuery::new(
                        Box::new(TermQuery::new(term, IndexRecordOption::WithFreqs)),
                        boost,
                    )),
                ));
            }
        }
        let hits = searcher.search(
            &BooleanQuery::new(parts),
            &TopDocs::with_limit(20).order_by_score(),
        )?;
        let mut position = None;
        for (i, (_, addr)) in hits.into_iter().take(10).enumerate() {
            let row: TantivyDocument = searcher.doc(addr)?;
            if row
                .get_first(index.id)
                .and_then(|v| v.as_str())
                .ok_or("missing stored id")?
                == label["id"].as_str().ok_or("missing target")?
            {
                position = Some(i + 1);
                break;
            }
        }
        ranks.push(position);
    }
    Ok(ranks)
}

struct Reference {
    index: Index,
    id: Field,
    fields: [(Field, f32); 3],
}
pub fn run(path: &str) -> Result<()> {
    let input: Json = serde_json::from_reader(std::fs::File::open(path)?)?;
    let mut schema = Schema::builder();
    let id = schema.add_text_field("id", STRING | STORED);
    let fields = [
        (schema.add_text_field("text", TEXT), 4.),
        (schema.add_text_field("signature", TEXT), 2.),
        (schema.add_text_field("doc", TEXT), 1.),
    ];
    let index = Reference {
        index: Index::create_in_ram(schema.build()),
        id,
        fields,
    };
    let mut writer: IndexWriter = index.index.writer_with_num_threads(1, 50_000_000)?;
    for r in input["records"].as_array().ok_or("records")? {
        writer.add_document(doc!(id=>r["id"].as_str().ok_or("id")?, fields[0].0=>r["text"].as_str().ok_or("text")?,fields[1].0=>r["fields"]["signature"].as_str().unwrap_or_default(),fields[2].0=>r["fields"]["doc"].as_str().unwrap_or_default()))?;
    }
    writer.commit()?;
    let labels = input["labels"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or("labels")?;
    let ranks = rank(&index, labels)?;
    let hits = ranks.iter().flatten().filter(|v| **v <= 5).count();
    let mrr = ranks
        .iter()
        .flatten()
        .map(|v| 1. / (*v as f64))
        .sum::<f64>()
        / labels.len() as f64;
    println!("n={} hits@5={} MRR@10={mrr:.3}", labels.len(), hits);
    Ok(())
}
