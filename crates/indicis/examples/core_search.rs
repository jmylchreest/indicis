//! Minimal linked consumer for the build matrix.
fn main() -> Result<(), indicis::Error> {
    let mut index = indicis::Index::default();
    index.upsert(indicis::Record::new("example", "1", "small search"))?;
    let found = index.search(&indicis::Request::literal("small"), |_, _| true)?;
    assert_eq!(found.hits.len(), 1);
    println!("{:?}", indicis::build_capabilities());
    #[cfg(feature = "durable")]
    assert_eq!(
        indicis::capabilities().len(),
        1 + indicis::ResidentOptions::all(1024).engines.len()
    );
    Ok(())
}
