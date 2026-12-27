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

#[test]
fn logged_edits_replay_after_reopen() {
    let dir = tempfile::tempdir().expect("store");
    let path = dir.path();
    let tmp = tempfile::tempdir().expect("scratch");
    import_stream(
        path,
        Weights::default(),
        [Ok(Record::new("n", "1", "old"))],
        tmp.path(),
        || false,
    )
    .expect("import");
    let changes = Changes {
        records: vec![Record::new("n", "2", "new")],
        delete: vec![indicis::Key {
            namespace: "n".into(),
            id: "1".into(),
        }],
    };
    assert_eq!(indicis::log_ranges(path, 1, &changes, || false), Ok(2));
    assert!(matches!(FileStore::open(path), Err(Error::Cancelled)));
    let log = path.join("pending-edits-v1");
    let bytes = std::fs::read(&log).expect("read");
    std::fs::write(&log, &bytes[..33]).expect("truncate");
    assert_eq!(recover_ranges(path, || false), Err(Error::Invalid));
    std::fs::write(&log, bytes).expect("restore");
    assert_eq!(recover_ranges(path, || false), Ok(2));
    assert!(!log.exists());
    let mut db = indicis::Database::open(
        FileStore::open(path).expect("writer"),
        indicis::Options::default(),
    )
    .expect("db");
    let count = db
        .walk_records(
            2,
            || false,
            |r| {
                assert_eq!(r.id, "2");
                Ok(())
            },
        )
        .expect("walk");
    assert_eq!(count, 1);
}

#[test]
fn restart_during_log_replay() {
    const CHILD: &str = "INDICIS_CRASH_TEST_ROOT";
    if let Some(root) = std::env::var_os(CHILD) {
        let path = std::path::Path::new(&root);
        let changes = Changes {
            records: vec![Record::new("n", "1", "replacement")],
            delete: vec![],
        };
        indicis::log_ranges(path, 1, &changes, || false).expect("logged");
        let _ = recover_ranges(path, || {
            if path.join("pending-ranges-v1").exists() {
                // Leave both durable markers and release the writer lease by process exit.
                std::process::exit(71);
            }
            false
        });
        panic!("expected to interrupt verification");
    }
    let store = tempfile::tempdir().expect("store");
    let path = store.path();
    let tmp = tempfile::tempdir().expect("scratch");
    import_stream(
        path,
        Weights::default(),
        [Ok(Record::new("n", "1", "old"))],
        tmp.path(),
        || false,
    )
    .expect("import");
    let status = std::process::Command::new(std::env::current_exe().expect("binary"))
        .args(["--exact", "restart_during_log_replay"])
        .env(CHILD, path)
        .status()
        .expect("child");
    assert_eq!(status.code(), Some(71));
    assert!(path.join("pending-edits-v1").is_file());
    assert!(path.join("pending-ranges-v1").is_file());
    assert_eq!(recover_ranges(path, || false), Ok(2));
    assert_eq!(recover_ranges(path, || false), Ok(2));
    let mut db = indicis::Database::open(
        FileStore::open(path).expect("writer"),
        indicis::Options::default(),
    )
    .expect("db");
    assert_eq!(
        db.walk_records(
            2,
            || false,
            |row| {
                assert_eq!(row.text, "replacement");
                Ok(())
            }
        ),
        Ok(1)
    );
}
