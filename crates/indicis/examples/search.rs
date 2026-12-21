//! Search an in-memory index and print the matching record IDs.
use indicis::{Index, Record, Request};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut index = Index::default();
    index.upsert(Record::new("work", "deploy", "kubectl logs -n production"))?;

    let query = Request::literal("prod ctl");
    let results = index.search(&query, |source, _| source == "work")?;
    for hit in results.hits {
        println!("{}", hit.id);
    }
    Ok(())
}
