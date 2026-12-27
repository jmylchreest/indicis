//! Terminate an isolated writer while it still holds the lease.
use indicis::{
    Changes, Database, FileStore, Options, Record, WalBudget, Weights, append_ranges,
    import_stream, recover_ranges,
};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
};

// A sibling fork can briefly inherit a fixture's exclusive file lock
// before exec closes it. Isolate parent fixtures during crash tests.
static FIXTURE: std::sync::Mutex<()> = std::sync::Mutex::new(());

const CHILD: &str = "INDICIS_KILL_TEST_DIR";

fn segments(path: &Path) -> usize {
    std::fs::read_dir(path)
        .expect("dir")
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("wal-"))
        .count()
}

fn writer(path: &Path) {
    let push = |word| {
        append_ranges(
            path,
            1,
            &Changes {
                records: vec![Record::new("n", "1", word)],
                delete: vec![],
            },
            WalBudget {
                bytes: 8192,
                batches: 2,
            },
            || {
                if segments(path) == 2 {
                    // The second segment exists but its descriptor is still unpublished.
                    println!("ready");
                    std::io::stdout().flush().expect("signal");
                    std::thread::sleep(std::time::Duration::from_secs(10));
                    panic!("parent did not terminate child");
                }
                false
            },
        )
    };
    assert_eq!(push("acknowledged").expect("first batch").batches, 1);
    let _ = push("uncommitted");
    panic!("missed crash point");
}

#[test]
fn interrupted_descriptor_replacement() {
    if let Some(path) = std::env::var_os(CHILD) {
        writer(Path::new(&path));
        return;
    }
    let _fixture = FIXTURE.lock().expect("fixture");
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    import_stream(
        path,
        Weights::default(),
        [Ok(Record::new("n", "1", "old"))],
        tmp.path(),
        || false,
    )
    .expect("import");
    let mut child = Command::new(std::env::current_exe().expect("test"))
        .args([
            "--exact",
            "interrupted_descriptor_replacement",
            "--nocapture",
        ])
        .env(CHILD, path)
        .stdout(Stdio::piped())
        .spawn()
        .expect("child");
    let ready = BufReader::new(child.stdout.take().expect("signal"))
        .lines()
        .map_while(Result::ok)
        .any(|s| s.ends_with("ready"));
    let _ = child.kill();
    assert!(!child.wait().expect("wait").success());
    assert!(ready);
    assert_eq!(segments(path), 2);
    assert_eq!(recover_ranges(path, || false), Ok(2));
    assert_eq!(recover_ranges(path, || false), Ok(2));
    let mut db =
        Database::open(FileStore::open(path).expect("lease"), Options::default()).expect("open");
    assert_eq!(
        db.walk_records(
            2,
            || false,
            |row| {
                assert_eq!(row.text, "acknowledged");
                Ok(())
            }
        ),
        Ok(1)
    );
    assert_eq!(segments(path), 1);
    // The interrupted descriptor staging file and the unused payload.
    assert_eq!(db.collect(2, 2, true), Ok(2));
    assert_eq!(db.collect(2, 2, false), Ok(0));
    assert_eq!(segments(path), 0);
}

#[test]
fn recover_acknowledged_groups() {
    kill_group("recover_acknowledged_groups", false, Mode::Segmented);
}

#[test]
fn recover_background_groups() {
    kill_group("recover_background_groups", true, Mode::Segmented);
}

#[test]
fn recover_inline_groups() {
    kill_group("recover_inline_groups", false, Mode::Inline);
}

#[test]
fn recover_background_inline() {
    kill_group("recover_background_inline", true, Mode::Inline);
}

#[test]
fn recover_promoted_groups() {
    kill_group("recover_promoted_groups", true, Mode::Adaptive);
}

#[derive(Clone, Copy)]
enum Mode {
    Inline,
    Segmented,
    Adaptive,
}

fn child_group(path: std::ffi::OsString, background: bool, mode: Mode) -> ! {
    use indicis::{GroupOptions, GroupPolicy, GroupWriter, Key};
    use std::time::Duration;
    let options = GroupOptions {
        requests: 1,
        bytes: 65536,
        delay: Duration::ZERO,
        policy: if background {
            GroupPolicy::AsyncCheckpointed {
                batches: 8,
                bytes: 256 << 10,
                interval: Duration::from_secs(60),
            }
        } else {
            GroupPolicy::Checkpointed {
                batches: 8,
                bytes: 256 << 10,
                interval: Duration::from_secs(60),
            }
        },
    };
    let w = if matches!(mode, Mode::Adaptive) {
        GroupWriter::open_adaptive(
            path,
            1,
            options,
            false,
            indicis::CheckpointLayout::default(),
        )
    } else if matches!(mode, Mode::Inline) {
        GroupWriter::open_inline(
            path,
            1,
            options,
            false,
            indicis::CheckpointLayout::default(),
        )
    } else {
        GroupWriter::open(path, 1, options)
    }
    .expect("open");
    let repeats = if matches!(mode, Mode::Adaptive) {
        8000
    } else {
        1
    };
    for text in [
        "first".repeat(repeats),
        "second".repeat(repeats),
        "last".to_string(),
    ] {
        assert_eq!(
            w.commit(Changes {
                records: vec![Record::new("n", "2", text)],
                delete: vec![Key {
                    namespace: "n".into(),
                    id: "1".into()
                }]
            }),
            Ok(2)
        );
    }
    println!("ready");
    std::io::stdout().flush().expect("signal");
    std::thread::sleep(Duration::from_secs(20));
    panic!("missed crash point");
}
fn kill_group(test: &str, background: bool, mode: Mode) {
    use indicis::Storage;
    if let Some(path) = std::env::var_os(CHILD) {
        child_group(path, background, mode);
    }
    let _fixture = FIXTURE.lock().expect("fixture");
    let dir = tempfile::tempdir().expect("store");
    let scratch = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    import_stream(
        path,
        Weights::default(),
        [Ok(Record::new("n", "1", "old"))],
        scratch.path(),
        || false,
    )
    .expect("import");
    let mut child = Command::new(std::env::current_exe().expect("test"))
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, path)
        .stdout(Stdio::piped())
        .spawn()
        .expect("child");
    let ready = BufReader::new(child.stdout.take().expect("signal"))
        .lines()
        .map_while(Result::ok)
        .any(|s| s.ends_with("ready"));
    let _ = child.kill();
    assert!(!child.wait().expect("wait").success());
    assert!(ready);
    assert_eq!(
        FileStore::open_readonly(path)
            .expect("reader")
            .latest_generation(),
        Ok(1)
    );
    assert_eq!(
        segments(path),
        match mode {
            Mode::Inline => 0,
            Mode::Adaptive => 2,
            Mode::Segmented => 3,
        }
    );
    assert_eq!(recover_ranges(path, || false), Ok(2));
    assert_eq!(recover_ranges(path, || false), Ok(2));
    assert_eq!(segments(path), 0);
    let mut db =
        Database::open(FileStore::open(path).expect("lease"), Options::default()).expect("open");
    assert_eq!(
        db.walk_records(
            2,
            || false,
            |row| {
                assert_eq!(row.id, "2");
                assert_eq!(row.text, "last");
                Ok(())
            }
        ),
        Ok(1)
    );
}
