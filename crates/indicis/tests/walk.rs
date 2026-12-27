//! Offline visitors must fail closed even after delivering provisional records.
use indicis::{Database, Error, FileStore, Options, Record, Weights, import_stream};
use std::collections::BTreeMap;

#[test]
fn walk_reopens_checks_and_propagates_failures() {
    let tmp = tempfile::tempdir().expect("directory");
    let scratch = tempfile::tempdir().expect("scratch");
    let input = (0..1000).map(|i| {
        Ok(Record::new(
            "ns",
            format!("{}", i % 700),
            format!("row {i}"),
        ))
    });
    import_stream(
        tmp.path(),
        Weights::default(),
        input,
        scratch.path(),
        || false,
    )
    .expect("import");
    let mut db = Database::open(
        FileStore::open(tmp.path()).expect("store"),
        Options::default(),
    )
    .expect("open");
    assert_eq!(
        db.walk_records(2, || false, |_| Err(Error::Limit)),
        Err(Error::Expired)
    );
    assert_eq!(
        db.walk_records(1, || true, |_| Err(Error::Limit)),
        Err(Error::Cancelled)
    );
    assert_eq!(
        db.walk_records(1, || false, |_| Err(Error::Limit)),
        Err(Error::Limit)
    );
    let mut seen = BTreeMap::new();
    let count = db
        .walk_records(
            1,
            || false,
            |r| {
                assert!(seen.insert(r.id.clone(), r.text.clone()).is_none());
                Ok(())
            },
        )
        .expect("walk");
    assert_eq!(count, 700);
    for i in 0..700 {
        let latest = if i < 300 { i + 700 } else { i };
        assert_eq!(seen[&i.to_string()], format!("row {latest}"));
    }
    let file = std::fs::read_dir(tmp.path())
        .expect("list")
        .flatten()
        .find(|f| f.file_name().to_string_lossy().starts_with("block-"))
        .expect("block");
    std::fs::write(file.path(), b"damaged").expect("damage");
    assert!(db.walk_records(1, || false, |_| Ok(())).is_err());
}
