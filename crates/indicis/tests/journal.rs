//! Crash boundaries around pending roots and visible commits.
use indicis::{
    Changes, Error, FileStore, Record, Storage, Weights, import_stream, journal_ranges,
    recover_ranges,
};
#[test]
fn published_or_pending() {
    let dir = tempfile::tempdir().expect("store");
    let path = dir.path();
    let scratch = tempfile::tempdir().expect("scratch");
    import_stream(
        path,
        Weights::default(),
        [Ok(Record::new("n", "1", "old"))],
        scratch.path(),
        || false,
    )
    .expect("import");
    let head = || {
        FileStore::open_readonly(path)
            .expect("reader")
            .latest_generation()
            .expect("head")
    };
    let stage = |n| {
        journal_ranges(
            path,
            n,
            Changes {
                records: vec![Record::new("n", "1", "new")],
                delete: vec![],
            },
            || false,
        )
    };
    assert_eq!(stage(1), Ok(2));
    assert_eq!(head(), 1);
    assert!(matches!(FileStore::open(path), Err(Error::Cancelled)));
    assert_eq!(recover_ranges(path, || true), Err(Error::Cancelled));
    let pending = path.join("pending-ranges-v1");
    let bytes = std::fs::read(&pending).expect("journal");
    std::fs::write(&pending, b"broken").expect("damage");
    assert!(recover_ranges(path, || false).is_err());
    assert_eq!(head(), 1);
    std::fs::write(&pending, &bytes).expect("restore");
    assert_eq!(recover_ranges(path, || false), Ok(2));
    assert_eq!(head(), 2);
    assert_eq!(recover_ranges(path, || false), Ok(2));
    // A crash after durable commit creation but before journal removal.
    std::fs::write(&pending, &bytes).expect("restore");
    assert_eq!(recover_ranges(path, || false), Ok(2));
    assert!(!pending.exists());
    assert_eq!(stage(1), Err(Error::Expired));
}
