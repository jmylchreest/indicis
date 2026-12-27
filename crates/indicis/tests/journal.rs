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

#[test]
fn replay_at_each_cancellation_boundary() -> Result<(), Error> {
    use indicis::extend_ranges;
    let tmp = tempfile::tempdir().expect("scratch");
    let mut stop = 1;
    loop {
        let dir = tempfile::tempdir().expect("store");
        let path = dir.path();
        import_stream(
            path,
            Weights::default(),
            [Ok(Record::new("n", "1", "old"))],
            tmp.path(),
            || false,
        )?;
        for value in ["first", "last"] {
            extend_ranges(
                path,
                1,
                &Changes {
                    records: vec![Record::new("n", "1", value)],
                    delete: vec![],
                },
                || false,
            )?;
        }
        let calls = std::cell::Cell::new(0);
        let result = recover_ranges(path, || {
            calls.set(calls.get() + 1);
            calls.get() >= stop
        });
        if result == Err(Error::Cancelled) {
            assert_eq!(FileStore::open_readonly(path)?.latest_generation()?, 1);
            assert!(FileStore::open(path).is_err());
        } else {
            assert_eq!(result?, 2);
        }
        assert_eq!(recover_ranges(path, || false)?, 2);
        assert_eq!(recover_ranges(path, || false)?, 2);
        let mut db = indicis::Database::open(FileStore::open(path)?, indicis::Options::default())?;
        assert_eq!(
            db.walk_records(
                2,
                || false,
                |r| {
                    assert_eq!(r.text, "last");
                    Ok(())
                }
            )?,
            1
        );
        if calls.get() < stop {
            break;
        }
        stop += 1;
        assert!(stop < 512);
    }
    Ok(())
}

#[test]
fn mixed_batches_match_reference_map() -> Result<(), Error> {
    use indicis::{Key, extend_ranges};
    let tmp = tempfile::tempdir().expect("scratch");
    let dir = tempfile::tempdir().expect("store");
    let path = dir.path();
    import_stream(
        path,
        Weights::default(),
        [Ok(Record::new("n", "0", "initial"))],
        tmp.path(),
        || false,
    )?;
    let mut expected = std::collections::BTreeMap::from([("0".to_string(), "initial".to_string())]);
    let mut seed = 2026u64;
    for n in 1..=12 {
        for batch in 0..4 {
            let mut changes = Changes::default();
            for i in 0..12 {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let id = ((seed >> 32) % 37).to_string();
                if seed.is_multiple_of(4) {
                    changes.delete.push(Key {
                        namespace: "n".into(),
                        id,
                    });
                } else {
                    let text = format!("revision {n} {batch} {i}");
                    expected.insert(id.clone(), text.clone());
                    changes.records.push(Record::new("n", id, text));
                }
            }
            for k in &changes.delete {
                expected.remove(&k.id);
            }
            assert_eq!(extend_ranges(path, n, &changes, || false)?, n + 1);
        }
        let generation = if n % 2 == 0 {
            indicis::recover_changed_ranges(path, || false)?
        } else {
            recover_ranges(path, || false)?
        };
        assert_eq!(generation, n + 1);
        let mut db = indicis::Database::open(FileStore::open(path)?, indicis::Options::default())?;
        let mut actual = std::collections::BTreeMap::new();
        db.walk_records(
            generation,
            || false,
            |r| {
                assert!(actual.insert(r.id.clone(), r.text.clone()).is_none());
                Ok(())
            },
        )?;
        assert_eq!(expected, actual);
    }
    Ok(())
}

#[test]
fn segmented_checkpoint_and_private_ranked_view() -> Result<(), Error> {
    use indicis::{Key, PageOptions, Request, WalBudget, append_ranges, search_pending_ranges};
    let dir = tempfile::tempdir().expect("store");
    let path = dir.path();
    let tmp = tempfile::tempdir().expect("scratch");
    import_stream(
        path,
        Weights::default(),
        (0..4).map(|i| Ok(Record::new("n", i.to_string(), "old"))),
        tmp.path(),
        || false,
    )?;
    let budget = WalBudget {
        bytes: 4096,
        batches: 3,
    };
    let push = |i: &str| {
        append_ranges(
            path,
            1,
            &Changes {
                records: vec![Record::new("n", i, "new")],
                delete: vec![Key {
                    namespace: "n".into(),
                    id: "3".into(),
                }],
            },
            budget,
            || false,
        )
    };
    assert_eq!(push("1")?.batches, 1);
    assert_eq!(push("1")?.batches, 2);
    assert_eq!(push("2")?.batches, 3);
    assert!(matches!(push("0"), Err(Error::Limit)));
    assert_eq!(
        indicis::extend_ranges(path, 1, &Changes::default(), || false),
        Err(Error::Cancelled)
    );
    let read = |word: &str| {
        search_pending_ranges(
            path,
            1,
            &Request::literal(word),
            PageOptions {
                workspace: 1 << 20,
                cache: 0,
                shared: None,
            },
            |_, id| id != "2",
            || false,
        )
    };
    let before = read("new")?;
    assert_eq!(before.total, 1);
    assert_eq!(read("old")?.total, 1);
    assert_eq!(FileStore::open_readonly(path)?.latest_generation()?, 1);
    let segment = || {
        std::fs::read_dir(path)
            .expect("dir")
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with("wal-"))
    };
    let file = segment().expect("segment").path();
    let bytes = std::fs::read(&file).expect("bytes");
    std::fs::write(&file, b"incomplete").expect("tear");
    assert_eq!(recover_ranges(path, || false), Err(Error::Invalid));
    std::fs::write(&file, bytes).expect("restore");
    assert_eq!(recover_ranges(path, || false)?, 2);
    assert!(segment().is_none());
    assert_eq!(recover_ranges(path, || false)?, 2);
    let mut reader = indicis::PagedReader::open(
        FileStore::open_readonly(path)?,
        PageOptions {
            workspace: 1 << 20,
            cache: 0,
            shared: None,
        },
    )?;
    let after = reader.search_until(&Request::literal("new"), |_, id| id != "2", || false)?;
    assert_eq!(
        serde_json::to_value(before).expect("before"),
        serde_json::to_value(after).expect("after")
    );
    Ok(())
}

#[test]
fn collection_respects_wal_fences() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("db");
    let tmp = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    indicis::import_stream(
        path,
        indicis::Weights::default(),
        [Ok(indicis::Record::new("n", "a", "text"))],
        tmp.path(),
        || false,
    )?;
    let mut db =
        indicis::Database::open(indicis::FileStore::open(path)?, indicis::Options::default())?;
    let segment = path.join(format!("wal-{}", "a".repeat(64)));
    let other = path.join("wal-notes");
    std::fs::write(&segment, b"unused").expect("segment");
    std::fs::write(&other, b"keep").expect("other");
    for fence in ["pending-edits-v1", "pending-ranges-v1"] {
        let marker = path.join(fence);
        std::fs::write(&marker, b"unreadable").expect("marker");
        assert_eq!(db.collect(1, 1, true)?, 0);
        assert!(segment.exists());
        std::fs::remove_file(marker).expect("clear");
    }
    assert_eq!(db.collect(1, 1, false)?, 1);
    assert!(segment.exists());
    assert_eq!(db.collect(1, 1, true)?, 1);
    assert!(!segment.exists() && other.exists());
    Ok(())
}

#[test]
fn retry_can_publish_immutable_objects_left_before_the_directory_barrier() {
    let dir = tempfile::tempdir().expect("store");
    let scratch = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    import_stream(
        path,
        Weights::default(),
        [Ok(Record::new("n", "1", "before"))],
        scratch.path(),
        || false,
    )
    .expect("import");
    let ranges = || {
        std::fs::read_dir(path)
            .expect("list")
            .filter(|entry| {
                entry
                    .as_ref()
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .starts_with("range-")
            })
            .count()
    };
    let before = ranges();
    let change = || Changes {
        records: vec![Record::new("n", "1", "after")],
        delete: Vec::new(),
    };
    assert_eq!(
        journal_ranges(path, 1, change(), || ranges() > before),
        Err(Error::Cancelled)
    );
    assert!(!path.join("pending-ranges-v1").exists());
    assert!(!path.join("commit-2").exists());
    let interrupted = ranges();
    assert!(interrupted > before);
    assert_eq!(journal_ranges(path, 1, change(), || false), Ok(2));
    assert_eq!(ranges(), interrupted);
    assert_eq!(recover_ranges(path, || false), Ok(2));
    indicis::verify_snapshot(path, 1, || false).expect("original");
    indicis::verify_snapshot(path, 2, || false).expect("recovered");
}

fn group_fixture() -> Result<tempfile::TempDir, Error> {
    let dir = tempfile::tempdir().expect("store");
    let scratch = tempfile::tempdir().expect("scratch");
    import_stream(
        dir.path(),
        Weights::default(),
        [Ok(Record::new("n", "1", "old"))],
        scratch.path(),
        || false,
    )?;
    Ok(dir)
}
fn group_edit(text: &str) -> Changes {
    Changes {
        records: vec![Record::new("n", "1", text)],
        delete: vec![],
    }
}
const fn group_options(policy: indicis::GroupPolicy) -> indicis::GroupOptions {
    indicis::GroupOptions {
        requests: 8,
        bytes: 4096,
        delay: std::time::Duration::from_secs(60),
        policy,
    }
}
#[test]
fn group_order_barriers_and_drain() -> Result<(), Error> {
    use indicis::{GroupPolicy, GroupWriter};
    for policy in [
        GroupPolicy::Published,
        GroupPolicy::Journalled,
        GroupPolicy::Pipelined,
    ] {
        let dir = group_fixture()?;
        let path = dir.path();
        assert!(matches!(
            GroupWriter::open(path, 2, group_options(policy)),
            Err(Error::Expired)
        ));
        let w = GroupWriter::open(path, 1, group_options(policy))?;
        assert!(FileStore::open(path).is_err());
        assert_eq!(w.flush(), Ok(1));
        let a = w.submit(group_edit("first"))?;
        assert!(matches!(
            w.submit(group_edit(&"x".repeat(5000))),
            Err(Error::Limit)
        ));
        let mut del = group_edit("second");
        del.delete.push(indicis::Key {
            namespace: "n".into(),
            id: "1".into(),
        });
        let b = w.submit(del)?;
        let c = w.submit(group_edit("last"))?;
        assert_eq!(w.flush(), Ok(2));
        for t in [a, b, c] {
            assert_eq!(t.wait(), Ok(2));
        }
        let mut db =
            indicis::Database::open(FileStore::open_readonly(path)?, indicis::Options::default())?;
        assert_eq!(
            db.walk_records(
                2,
                || false,
                |r| {
                    assert_eq!(r.text, "last");
                    Ok(())
                }
            )?,
            1
        );
        let pending = w.submit(group_edit("drained"))?;
        drop(w);
        assert_eq!(pending.wait(), Ok(3));
        assert_eq!(recover_ranges(path, || false), Ok(3));
    }
    Ok(())
}

#[test]
fn journal_receipt_survives_failed_publication() -> Result<(), Error> {
    let dir = group_fixture()?;
    let path = dir.path();
    let mut options = group_options(indicis::GroupPolicy::Journalled);
    options.requests = 1;
    let w = indicis::GroupWriter::open(path, 1, options)?;
    let pending = path.join("pending-ranges-v1");
    std::fs::create_dir(&pending).expect("obstruct publication");
    assert_eq!(w.commit(group_edit("recover me")), Ok(2));
    assert_eq!(w.flush(), Err(Error::Invalid));
    assert_eq!(w.commit(group_edit("too late")), Err(Error::Invalid));
    drop(w);
    std::fs::remove_dir(pending).expect("clear obstruction");
    assert_eq!(FileStore::open_readonly(path)?.latest_generation()?, 1);
    assert!(matches!(FileStore::open(path), Err(Error::Cancelled)));
    assert_eq!(recover_ranges(path, || false), Ok(2));
    let mut db = indicis::Database::open(FileStore::open(path)?, indicis::Options::default())?;
    assert_eq!(
        db.walk_records(
            2,
            || false,
            |r| {
                assert_eq!(r.text, "recover me");
                Ok(())
            }
        )?,
        1
    );
    Ok(())
}

const fn checkpoint_options(
    batches: usize,
    bytes: usize,
    interval: std::time::Duration,
) -> indicis::GroupOptions {
    indicis::GroupOptions {
        requests: 1,
        bytes,
        delay: std::time::Duration::ZERO,
        policy: indicis::GroupPolicy::Checkpointed {
            batches,
            bytes,
            interval,
        },
    }
}

#[test]
fn checkpoint_thresholds_and_idle_publication() -> Result<(), Error> {
    use indicis::GroupWriter;
    use std::time::{Duration, Instant};
    let dir = group_fixture()?;
    let p = dir.path();
    let minute = Duration::from_secs(60);
    let head = || FileStore::open_readonly(p)?.latest_generation();
    assert!(matches!(
        GroupWriter::open(p, 1, checkpoint_options(0, 512, minute)),
        Err(Error::Invalid)
    ));
    let w = GroupWriter::open(p, 1, checkpoint_options(3, 4096, minute))?;
    assert_eq!(w.commit(group_edit("first"))?, 2);
    assert_eq!(w.commit(group_edit("second"))?, 2);
    assert_eq!(head()?, 1);
    assert_eq!(w.commit(group_edit("third"))?, 2);
    assert_eq!(w.commit(group_edit("fourth"))?, 3);
    assert_eq!(head()?, 2);
    assert_eq!(w.flush()?, 3);
    assert_eq!(head()?, 3);
    drop(w);
    let w = GroupWriter::open_incremental(p, 3, checkpoint_options(8, 512, minute))?;
    assert!(matches!(
        w.submit(group_edit(&"x".repeat(600))),
        Err(Error::Limit)
    ));
    assert_eq!(w.commit(group_edit(&"x".repeat(300)))?, 4);
    assert_eq!(w.commit(group_edit(&"y".repeat(300)))?, 5);
    assert_eq!(head()?, 4);
    drop(w);
    assert_eq!(head()?, 5);
    let w = GroupWriter::open(p, 5, checkpoint_options(8, 4096, Duration::from_millis(10)))?;
    assert_eq!(w.commit(group_edit("idle"))?, 6);
    let start = Instant::now();
    while head()? == 5 {
        assert!(start.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(w.flush()?, 6);
    Ok(())
}

#[test]
fn wait_releases_partially_filled_group() -> Result<(), Error> {
    use std::time::Duration;
    let dir = group_fixture()?;
    let mut options = checkpoint_options(4, 512, Duration::from_secs(60));
    options.requests = 8;
    options.delay = Duration::from_secs(60);
    let w = indicis::GroupWriter::open(dir.path(), 1, options)?;
    let first = w.submit(group_edit(&"x".repeat(300)))?;
    assert!(matches!(
        w.submit(group_edit(&"y".repeat(300))),
        Err(Error::Limit)
    ));
    let second = w.submit_wait(group_edit(&"z".repeat(300)), Duration::from_secs(10))?;
    assert_eq!(w.flush()?, 3);
    assert_eq!(first.wait()?, 2);
    assert_eq!(second.wait()?, 3);
    Ok(())
}

#[test]
fn inline_checkpoints_charge_repeated_edits_and_reject_damage() -> Result<(), Error> {
    use indicis::{CheckpointLayout, GroupWriter};
    let dir = group_fixture()?;
    let path = dir.path();
    let change = || group_edit("replace");
    let bytes = 2 * serde_json::to_vec(&change()).expect("payload").len();
    let options = checkpoint_options(8, bytes, std::time::Duration::from_secs(60));
    let writer = GroupWriter::open_inline(path, 1, options, false, CheckpointLayout::default())?;
    for generation in [2, 2, 3] {
        assert_eq!(writer.commit(change())?, generation);
    }
    let stats = writer.stats();
    assert_eq!((stats.journal_groups, stats.journal_files), (3, 3));
    assert!(stats.journal_bytes > 0);
    let log = path.join("pending-edits-v1");
    let original = std::fs::read(&log).expect("read");
    std::fs::write(&log, b"bad").expect("damage");
    assert_eq!(writer.commit(change()), Err(Error::Invalid));
    assert_eq!(writer.flush(), Err(Error::Invalid));
    drop(writer);
    assert!(recover_ranges(path, || false).is_err());
    assert_eq!(FileStore::open_readonly(path)?.latest_generation()?, 2);
    std::fs::write(log, original).expect("restore");
    assert_eq!(recover_ranges(path, || false)?, 3);
    Ok(())
}

#[test]
fn adaptive_rewrite_limit_preserves_checkpoint_accounting() -> Result<(), Error> {
    let dir = group_fixture()?;
    let writer = indicis::GroupWriter::open_adaptive(
        dir.path(),
        1,
        checkpoint_options(9, 65536, std::time::Duration::from_secs(60)),
        false,
        indicis::CheckpointLayout::default(),
    )?;
    for i in 0..10 {
        let changes = Changes {
            records: vec![Record::new("n", i.to_string(), "x".repeat(1024))],
            delete: vec![],
        };
        assert_eq!(writer.submit(changes)?.wait()?, if i < 9 { 2 } else { 3 });
    }
    assert_eq!(writer.flush()?, 3);
    let stats = writer.stats();
    assert_eq!(stats.journal_promotions, 1);
    assert!((5..=7).contains(&stats.inline_groups));
    drop(writer);
    indicis::verify_snapshot(dir.path(), 3, || false)?;
    Ok(())
}

#[test]
fn promotion_keeps_original_byte_charges() -> Result<(), Error> {
    let dir = group_fixture()?;
    let change = || group_edit(&"x".repeat(40000));
    let bytes = 3 * serde_json::to_vec(&change()).expect("payload").len();
    let options = checkpoint_options(8, bytes, std::time::Duration::from_secs(60));
    let writer = indicis::GroupWriter::open_adaptive(
        dir.path(),
        1,
        options,
        false,
        indicis::CheckpointLayout::default(),
    )?;
    for generation in [2, 2, 2, 3] {
        assert_eq!(writer.commit(change())?, generation);
    }
    assert_eq!(writer.flush()?, 3);
    let stats = writer.stats();
    assert_eq!((stats.journal_promotions, stats.inline_groups), (1, 2));
    Ok(())
}

#[test]
fn segmented_cleanup_shares_one_directory_barrier() -> Result<(), Error> {
    let dir = group_fixture()?;
    let options = checkpoint_options(2, 65536, std::time::Duration::from_secs(60));
    let writer = indicis::GroupWriter::open(dir.path(), 1, options)?;
    for text in ["one", "two"] {
        assert_eq!(writer.commit(group_edit(text))?, 2);
    }
    assert_eq!(writer.flush()?, 2);
    let s = writer.stats();
    assert_eq!(s.journal_files, 4);
    // Each journal file, immutable object, staged root and published root.
    assert_eq!(s.file_syncs, s.journal_files + s.object_files + 2);
    assert_ne!(s.max_file_sync_kind, "");
    assert!(s.file_sync_ns >= s.max_file_sync_ns && s.file_sync_ns >= s.object_sync_ns);
    #[cfg(unix)]
    {
        // Four journal installs, one object batch, two roots, combined
        // segment/descriptor cleanup, then the separate staged root removal.
        assert_eq!(s.directory_syncs, 9);
        assert_ne!(s.max_directory_sync_kind, "");
        assert!(s.directory_sync_ns >= s.max_directory_sync_ns);
    }
    #[cfg(not(unix))]
    assert_eq!((s.directory_syncs, s.max_directory_sync_kind), (0, ""));
    Ok(())
}

#[test]
fn staged_root_survives_every_subset_of_journal_deletions() -> Result<(), Error> {
    let dir = group_fixture()?;
    let path = dir.path();
    for text in ["one", "two"] {
        indicis::append_ranges(
            path,
            1,
            &group_edit(text),
            indicis::WalBudget {
                batches: 2,
                bytes: 65536,
            },
            || false,
        )?;
    }
    let reader = FileStore::open_readonly(path)?;
    let mut journal = Vec::new();
    for name in reader.list()? {
        if name == "pending-edits-v1" || name.starts_with("wal-") {
            journal.push((name.clone(), reader.get(&name)?));
        }
    }
    assert_eq!(journal.len(), 3);
    assert_eq!(recover_ranges(path, || false)?, 2);
    let published = reader.get("commit-2")?;
    for mask in 0..8 {
        // Model every durable subset of the descriptor and two payloads
        // while the independently synced publication marker remains.
        let mut store = FileStore::open(path)?;
        store.create("pending-ranges-v1", &published)?;
        for (i, (name, data)) in journal.iter().enumerate() {
            if mask & (1 << i) != 0 {
                store.create(name, data)?;
            }
        }
        drop(store);
        assert!(matches!(FileStore::open(path), Err(Error::Cancelled)));
        assert_eq!(recover_ranges(path, || false)?, 2);
        assert_eq!(recover_ranges(path, || false)?, 2);
        assert_eq!(reader.get("commit-2")?, published);
        let mut db = indicis::Database::open(FileStore::open(path)?, indicis::Options::default())?;
        db.collect(2, 2, true)?;
        assert!(journal.iter().all(|(name, _)| !path.join(name).exists()));
    }
    indicis::verify_snapshot(path, 2, || false)?;
    Ok(())
}
