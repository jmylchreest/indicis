//! Exercise real ENOSPC in the bounded private mount set up by scripts/storage-pressure.
use indicis::{
    Changes, CollectionReader, FileStore, OpenOptions, Record, Request, WalBudget, Weights,
    append_ranges, import_stream, recover_ranges, verify_snapshot,
};
use std::io::Write;
fn main() -> Result<(), indicis::Error> {
    assert_eq!(std::env::var("INDICIS_PRESSURE").as_deref(), Ok("isolated"));
    let store = tempfile::tempdir().expect("private store");
    let tmp = tempfile::tempdir().expect("scratch");
    let path = store.path();
    import_stream(
        path,
        Weights::default(),
        [Ok(Record::new("n", "1", "old"))],
        tmp.path(),
        || false,
    )?;
    let original = verify_snapshot(path, 1, || false)?.root_digest;
    let budget = WalBudget {
        bytes: 16384,
        batches: 4,
    };
    let append = |text| {
        append_ranges(
            path,
            1,
            &Changes {
                records: vec![Record::new("n", "1", text)],
                delete: vec![],
            },
            budget,
            || false,
        )
    };
    append("acknowledged")?;
    let log = path.join("pending-edits-v1");
    let marker = std::fs::read(&log).expect("descriptor");
    let mut fill = tempfile::tempfile().expect("filler");
    let mut length = 0;
    loop {
        assert!(length < 4 << 20, "expected a 2 MiB private mount");
        match fill.write_all(&[1; 4096]) {
            Ok(()) => length += 4096,
            Err(e) => {
                assert_eq!(e.kind(), std::io::ErrorKind::StorageFull);
                break;
            }
        }
    }
    assert!(append("no_space").is_err());
    assert_eq!(std::fs::read(&log).expect("descriptor"), marker);
    assert!(recover_ranges(path, || false).is_err());
    assert!(!path.join("commit-2").exists());
    assert_eq!(verify_snapshot(path, 1, || false)?.root_digest, original);
    // Permit one segment page but no space for the replacement descriptor.
    fill.set_len(length - 4096).expect("one page");
    assert!(append("unacknowledged").is_err());
    assert_eq!(std::fs::read(&log).expect("descriptor"), marker);
    drop(fill);
    assert_eq!(recover_ranges(path, || false)?, 2);
    assert_eq!(recover_ranges(path, || false)?, 2);
    verify_snapshot(path, 2, || false)?;
    let mut reader = CollectionReader::open(
        FileStore::open_readonly(path)?,
        OpenOptions::default(),
        |_, _| true,
    )?;
    for (word, count) in [("unacknowledged", 0), ("acknowledged", 1), ("old", 0)] {
        assert_eq!(reader.search(&Request::literal(word))?.total, count);
    }
    drop(reader);
    let orphans = || {
        std::fs::read_dir(path)
            .expect("store")
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("wal-"))
            .count()
    };
    assert_eq!(orphans(), 1);
    let mut db = indicis::Database::open(FileStore::open(path)?, indicis::Options::default())?;
    assert_eq!(db.collect(2, 2, false)?, 1);
    assert_eq!(orphans(), 1);
    assert_eq!(db.collect(2, 2, true)?, 1);
    assert_eq!(orphans(), 0);
    verify_snapshot(path, 2, || false)?;
    println!("ENOSPC recovery and orphan collection passed");
    Ok(())
}
