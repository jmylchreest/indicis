//! Reproducible synthetic primary key probe. Times exclude import and open.
use indicis::{
    CollectionReader, FileStore, Key, OpenOptions, Record, Residency, Weights, import_stream,
};
use std::time::Instant;
fn main() -> Result<(), indicis::Error> {
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    let records = (0..16384).map(|i| Ok(Record::new("n", i.to_string(), format!("symbol {i}"))));
    import_stream(dir.path(), Weights::default(), records, tmp.path(), || {
        false
    })?;
    let keys: Vec<_> = (0..512)
        .map(|i| Key {
            namespace: "n".into(),
            id: (i * 31).to_string(),
        })
        .collect();
    for mode in [Residency::Lazy, Residency::Budgeted, Residency::Full] {
        let mut reader = CollectionReader::open(
            FileStore::open_readonly(dir.path())?,
            OpenOptions {
                residency: mode,
                budget: 8 << 20,
                ..OpenOptions::default()
            },
            |_, _| true,
        )?;
        for _ in 0..3 {
            let t = Instant::now();
            for key in &keys {
                assert!(reader.lookup_until(key, &[], || false)?.is_some());
            }
            println!("{mode:?} single {:?}", t.elapsed());
            let start = Instant::now();
            assert!(
                reader
                    .lookup_many_until(&keys, &[], || false)?
                    .iter()
                    .all(Option::is_some)
            );
            println!("{mode:?} batch {:?}", start.elapsed());
        }
    }
    Ok(())
}
