//! Isolate process creation from tests that immediately reacquire file leases.
//! A concurrently spawned child may briefly inherit another test's descriptors
//! between fork and exec, even when those descriptors have close-on-exec set.
use indicis::{Changes, FileStore, Record, Weights, import_stream, recover_ranges};
#[test]
fn restart_during_log_replay() {
    const CHILD: &str = "INDICIS_CRASH_TEST_ROOT";
    if let Some(root) = std::env::var_os(CHILD) {
        let path = std::path::Path::new(&root);
        let changes = Changes {
            records: vec![Record::new("n", "1", "replacement")],
            delete: vec![],
        };
        if std::env::var_os("INDICIS_WAL_CHILD").is_some() {
            indicis::append_ranges(
                path,
                1,
                &changes,
                indicis::WalBudget {
                    bytes: 4096,
                    batches: 4,
                },
                || false,
            )
            .expect("wal");
        } else {
            indicis::log_ranges(path, 1, &changes, || false).expect("logged");
        }
        let _ = recover_ranges(path, || {
            if path.join("pending-ranges-v1").exists() {
                // Leave both durable markers and release the writer lease by process exit.
                std::process::exit(71);
            }
            false
        });
        panic!("expected to interrupt verification");
    }
    for mode in ["legacy", "wal"] {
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
        let mut cmd = std::process::Command::new(std::env::current_exe().expect("binary"));
        if mode == "wal" {
            cmd.env("INDICIS_WAL_CHILD", "1");
        }
        let status = cmd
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
}
