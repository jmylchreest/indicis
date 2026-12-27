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

#[test]
fn coalesced_log_preserves_last_edits() -> Result<(), Error> {
    use indicis::{Key, extend_ranges, recover_changed_ranges};
    let dir = tempfile::tempdir().expect("store");
    let path = dir.path();
    let tmp = tempfile::tempdir().expect("scratch");
    import_stream(
        path,
        Weights::default(),
        (0..256).map(|id| Ok(Record::new("n", id.to_string(), "base"))),
        tmp.path(),
        || false,
    )?;
    let key = |id: &str| Key {
        namespace: "n".into(),
        id: id.into(),
    };
    let changes = Changes {
        records: vec![Record::new("n", "1", "changed")],
        delete: vec![key("1"), key("2")],
    };
    assert_eq!(extend_ranges(path, 1, &changes, || false)?, 2);
    let file = path.join("pending-edits-v1");
    let prior = std::fs::read(&file).expect("log");
    assert_eq!(
        extend_ranges(path, 2, &changes, || false),
        Err(Error::Expired)
    );
    std::fs::write(&file, &prior[..39]).expect("tear");
    assert_eq!(
        extend_ranges(path, 1, &changes, || false),
        Err(Error::Invalid)
    );
    std::fs::write(&file, &prior).expect("restore");
    let later = Changes {
        records: vec![
            Record::new("n", "1", "restored"),
            Record::new("n", "3", "deleted"),
        ],
        delete: vec![key("3")],
    };
    assert_eq!(
        extend_ranges(path, 1, &later, || true),
        Err(Error::Cancelled)
    );
    assert_eq!(std::fs::read(&file).expect("log"), prior);
    assert_eq!(extend_ranges(path, 1, &later, || false)?, 2);
    assert_eq!(FileStore::open_readonly(path)?.latest_generation()?, 1);
    let view = indicis::pending_edits(path, 1)?;
    assert_eq!(
        view.lookup("n", "1").flatten().map(|r| r.text.as_str()),
        Some("restored")
    );
    assert!(matches!(view.lookup("n", "2"), Some(None)));
    assert!(matches!(view.lookup("n", "3"), Some(None)));
    assert!(view.lookup("n", "0").is_none());
    assert_eq!(recover_changed_ranges(path, || false)?, 2);
    assert_eq!(recover_ranges(path, || false)?, 2);
    let mut db = indicis::Database::open(FileStore::open(path)?, indicis::Options::default())?;
    assert_eq!(
        db.walk_records(
            2,
            || false,
            |r| {
                assert!(r.id != "2" && r.id != "3");
                if r.id == "1" {
                    assert_eq!(r.text, "restored");
                }
                Ok(())
            }
        )?,
        254
    );
    Ok(())
}

#[test]
fn change_leaf_target_without_reimport() -> Result<(), Error> {
    use indicis::commit_ranges_with_leaf_rows;
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    import_stream(
        path,
        Weights::default(),
        (0..1024).map(|n| Ok(Record::new("n", n.to_string(), "base"))),
        tmp.path(),
        || false,
    )?;
    for invalid in [0, 4097] {
        assert_eq!(
            commit_ranges_with_leaf_rows(path, 1, Changes::default(), invalid, || false),
            Err(Error::Invalid)
        );
    }
    let edits = || Changes {
        records: vec![Record::new("n", "0", "changed")],
        delete: vec![],
    };
    commit_ranges_with_leaf_rows(path, 1, edits(), 4, || false)?;
    indicis::commit_ranges(path, 2, edits(), || false)?;
    let base = indicis::verify_snapshot(path, 1, || false)?;
    let split = indicis::verify_snapshot(path, 3, || false)?;
    assert!(split.verified_objects > base.verified_objects);
    let mut db = indicis::Database::open(FileStore::open(path)?, indicis::Options::default())?;
    assert_eq!(
        db.walk_records(
            3,
            || false,
            |r| {
                assert_eq!(r.text, if r.id == "0" { "changed" } else { "base" });
                Ok(())
            }
        )?,
        1024
    );
    Ok(())
}
