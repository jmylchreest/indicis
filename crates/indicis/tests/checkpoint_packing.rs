//! Packed checkpoint objects must retain ordinary v4 identities across transfers.
use indicis::{
    Changes, CheckpointLayout, CollectionReader, Database, Error, FileStore, GroupOptions,
    GroupPolicy, GroupWriter, OpenOptions, Options, Record, Request, Storage, Weights,
    commit_ranges, create_overlay, export_snapshot, import_stream, pack_snapshot, verify_snapshot,
};
use std::{fs, path::Path, time::Duration};

fn search(path: &Path, generation: u64, count: usize) -> Result<(), Error> {
    let mut reader = CollectionReader::open_snapshot(
        FileStore::open_snapshot_source(path)?,
        generation,
        OpenOptions::default(),
        |_, _| true,
    )?;
    assert_eq!(reader.search(&Request::literal("needle"))?.total, count);
    Ok(())
}

fn checkpoint(path: &Path, parallel: bool) -> Result<(), Error> {
    let writer = GroupWriter::open_with_layout(
        path,
        1,
        GroupOptions {
            requests: 1,
            bytes: 65536,
            delay: Duration::ZERO,
            policy: GroupPolicy::AsyncCheckpointed {
                batches: 1,
                bytes: 65536,
                interval: Duration::from_secs(1),
            },
        },
        true,
        CheckpointLayout {
            parallel,
            packed: true,
        },
    )?;
    assert_eq!(
        writer.commit(Changes {
            records: (0..128)
                .map(|i| Record::new("n", i.to_string(), "needle"))
                .collect(),
            delete: vec![],
        })?,
        2
    );
    assert_eq!(writer.flush()?, 2);
    let stats = writer.stats();
    assert!(stats.object_files >= stats.objects.div_ceil(32));
    assert!(stats.object_files < stats.objects);
    Ok(())
}

#[test]
fn transfer_and_collect_shared_files() -> Result<(), Error> {
    for parallel in [false, true] {
        let dir = tempfile::tempdir().expect("source");
        let scratch = tempfile::tempdir().expect("scratch");
        let src = dir.path();
        import_stream(
            src,
            Weights::default(),
            [Ok(Record::new("n", "0", "old"))],
            scratch.path(),
            || false,
        )?;
        checkpoint(src, parallel)?;
        let store = FileStore::open_readonly(src)?;
        let lease = store.acquire_lease(2)?;
        let root = verify_snapshot(src, 2, || false)?.root_digest;
        search(src, 2, 128)?;
        let exported = tempfile::tempdir().expect("export");
        let overlay = tempfile::tempdir().expect("overlay");
        let pack = scratch.path().join("snapshot");
        assert_eq!(
            export_snapshot(src, exported.path(), 2, || false)?.root_digest,
            root
        );
        assert_eq!(pack_snapshot(src, &pack, 2, || false)?.root_digest, root);
        create_overlay(src, overlay.path(), 2, &root, || false)?;
        let loose = FileStore::open_readonly(exported.path())?;
        for name in loose
            .list()?
            .into_iter()
            .filter(|n| n.starts_with("block-"))
        {
            assert_eq!(
                fs::read(exported.path().join(&name)).expect("raw"),
                *store.get(&name)?
            );
        }
        commit_ranges(
            src,
            2,
            Changes {
                records: vec![Record::new("n", "0", "replacement")],
                delete: vec![],
            },
            || false,
        )?;
        let mut db = Database::open(FileStore::open(src)?, Options::default())?;
        db.collect(3, 1, true)?;
        search(src, 2, 128)?;
        drop(lease);
        db.collect(3, 1, true)?;
        assert!(!src.join("commit-2").exists());
        drop(db);
        let pinned = store.acquire_lease(3)?;
        let digest = verify_snapshot(src, 3, || false)?.root_digest;
        let names = store.list()?;
        let compact = |apply| indicis::compact_packs(src, &names, apply, || false);
        let plan = compact(false)?;
        assert!(plan.packs > 0 && plan.before_bytes > plan.after_bytes);
        assert_eq!(
            indicis::compact_packs(src, &names, true, || true),
            Err(Error::Cancelled)
        );
        assert_eq!(compact(true)?, plan);
        assert_eq!(compact(false)?.packs, 0);
        assert_eq!(verify_snapshot(src, 3, || false)?.root_digest, digest);
        drop(pinned);
        search(src, 3, 127)?;
        search(exported.path(), 2, 128)?;
        search(&pack, 2, 128)?;
        search(overlay.path(), 1, 128)?;
    }
    Ok(())
}

#[test]
fn corrupt_staged_pack_blocks_recovery_until_repaired() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("store");
    let scratch = tempfile::tempdir().expect("scratch");
    let path = dir.path();
    import_stream(
        path,
        Weights::default(),
        [Ok(Record::new("n", "0", "old"))],
        scratch.path(),
        || false,
    )?;
    let writer = GroupWriter::open_with_layout(
        path,
        1,
        GroupOptions {
            requests: 1,
            bytes: 4096,
            delay: Duration::ZERO,
            policy: GroupPolicy::Checkpointed {
                batches: 4,
                bytes: 8192,
                interval: Duration::from_secs(60),
            },
        },
        false,
        CheckpointLayout {
            parallel: false,
            packed: true,
        },
    )?;
    assert_eq!(
        writer.commit(Changes {
            records: vec![Record::new("n", "0", "needle")],
            delete: vec![],
        })?,
        2
    );
    let blocked = path.join("commit-2");
    fs::create_dir(&blocked).expect("obstruct publication");
    assert!(writer.flush().is_err());
    drop(writer);
    fs::remove_dir(blocked).expect("unblock");
    assert!(path.join("pending-ranges-v1").is_file());
    let store = FileStore::open_readonly(path)?;
    let name = store
        .list()?
        .into_iter()
        .find(|n| {
            n.starts_with("bundle-")
                && fs::read(path.join(n))
                    .expect("read")
                    .starts_with(b"IOBJ0001")
        })
        .expect("packed object");
    let file = path.join(name);
    let original = fs::read(&file).expect("read");
    fs::write(&file, &original[..16]).expect("truncate");
    assert!(indicis::recover_ranges(path, || false).is_err());
    assert_eq!(store.latest_generation()?, 1);
    assert!(matches!(FileStore::open(path), Err(Error::Cancelled)));
    fs::write(file, original).expect("restore");
    assert_eq!(indicis::recover_ranges(path, || false)?, 2);
    assert_eq!(indicis::recover_ranges(path, || false)?, 2);
    search(path, 2, 1)
}

#[test]
fn reuse_requires_identical_rows_and_boundaries() -> Result<(), Error> {
    let mut oracle = None;
    for original in [64, 4] {
        let dir = tempfile::tempdir().expect("store");
        let tmp = tempfile::tempdir().expect("scratch");
        let path = dir.path();
        // One root with 16 pages, or a single original page that must be split.
        let mut heat = indicis::RangeHeat::default();
        let ids: Vec<_> = (0..)
            .map(|i| format!("{i:06}"))
            .filter(|id| heat.record("n", id, 0) == 0)
            .take(64)
            .collect();
        indicis::configure_block_rows(path, original)?;
        import_stream(
            path,
            Weights::default(),
            ids.iter().map(|id| Ok(Record::new("n", id.clone(), "old"))),
            tmp.path(),
            || false,
        )?;
        indicis::configure_block_rows(path, 4)?;
        let mut pinned = CollectionReader::open_snapshot(
            FileStore::open_snapshot_source(path)?,
            1,
            OpenOptions::default(),
            |_, _| true,
        )?;
        let w = GroupWriter::open_with_layout(
            path,
            1,
            GroupOptions {
                requests: 1,
                bytes: 65536,
                delay: Duration::ZERO,
                policy: GroupPolicy::AsyncCheckpointed {
                    batches: 1,
                    bytes: 65536,
                    interval: Duration::from_secs(1),
                },
            },
            true,
            CheckpointLayout {
                parallel: true,
                packed: true,
            },
        )?;
        // Change a non-leading key. Matching only the first key would lose this edit.
        w.commit(Changes {
            records: vec![Record::new("n", ids[1].clone(), "needle")],
            delete: vec![],
        })?;
        assert_eq!(w.flush()?, 2);
        let stats = w.stats();
        assert_eq!(stats.leaf_visits, 1);
        assert_eq!(stats.reused_blocks, if original == 4 { 15 } else { 0 });
        assert!(stats.leaf_decoded_bytes > 0 && stats.leaf_encoded_bytes > 0);
        drop(w);
        assert_eq!(pinned.search(&Request::literal("old"))?.total, 64);
        search(path, 2, 1)?;
        let digest = verify_snapshot(path, 2, || false)?.root_digest;
        if let Some(previous) = &oracle {
            assert_eq!(previous, &digest);
        }
        oracle = Some(digest);
    }
    Ok(())
}

#[test]
fn portable_transfer_and_replica_failover() -> Result<(), Error> {
    use indicis::{snapshot_replicas, sync_snapshot};
    use std::{cell::Cell, time::Instant};
    let tmp = tempfile::tempdir().expect("workspace");
    let root = tmp.path();
    for n in ["src", "scratch", "first", "second", "copy", "loose"] {
        fs::create_dir(root.join(n)).expect("dir");
    }
    let src = root.join("src");
    let a = root.join("first");
    let b = root.join("second");
    let standalone = root.join("single");
    let count = 2048;
    indicis::import_stream_with_leaf_rows(
        &src,
        Weights::default(),
        (0..count).map(|i| Ok(Record::new("n", i.to_string(), "needle"))),
        &root.join("scratch"),
        256,
        || false,
    )?;
    let digest = pack_snapshot(&src, &standalone, 1, || false)?.root_digest;
    assert!(sync_snapshot(&src, &a, 1, &"0".repeat(64), || false).is_err());
    let calls = Cell::new(0);
    let stop = || {
        calls.set(calls.get() + 1);
        calls.get() > 70
    };
    assert!(matches!(
        sync_snapshot(&src, &a, 1, &digest, stop),
        Err(Error::Cancelled)
    ));
    assert!(!a.join("commit-1").exists());
    let start = Instant::now();
    let full = sync_snapshot(&standalone, &b, 1, &digest, || false)?;
    let cold = start.elapsed();
    let start = Instant::now();
    let loose = export_snapshot(&src, root.join("loose"), 1, || false)?;
    let separate = start.elapsed();
    assert_eq!(loose.root_digest, digest);
    sync_snapshot(&src, &a, 1, &digest, || false)?;
    let start = Instant::now();
    assert_eq!(
        sync_snapshot(&src, &a, 1, &digest, || false)?.copied_bytes,
        0
    );
    let reuse = start.elapsed();
    for entry in fs::read_dir(&a).expect("portable") {
        let e = entry.expect("file");
        if e.file_type().expect("type").is_file() && e.file_name() != ".indicis-lock" {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                assert_eq!(e.metadata().expect("metadata").nlink(), 1);
            }
            fs::copy(e.path(), root.join("copy").join(e.file_name())).expect("byte copy");
        }
    }
    search(&root.join("copy"), 1, count)?;
    let next = commit_ranges(
        &src,
        1,
        Changes {
            records: vec![Record::new("n", "2", "updated")],
            delete: vec![],
        },
        || false,
    )?;
    let after = verify_snapshot(&src, next, || false)?.root_digest;
    let start = Instant::now();
    let delta = sync_snapshot(&src, &a, next, &after, || false)?;
    println!(
        "packed={cold:?} loose={separate:?} retry={reuse:?} delta={:?} objects={}/{}",
        start.elapsed(),
        delta.copied_objects,
        full.copied_objects
    );
    assert!(delta.copied_objects > 0 && delta.copied_objects < full.copied_objects);
    assert!(matches!(
        sync_snapshot(&src, &a, 1, &digest, || false),
        Err(Error::AlreadyExists)
    ));
    search(&a, 1, count)?;
    search(&a, next, count - 1)?;
    let pack = fs::read_dir(&b)
        .expect("packs")
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("bundle-"))
        .expect("pack");
    fs::write(pack.path(), b"broken").expect("damage");
    assert!(verify_snapshot(&b, 1, || false).is_err());
    let replicas = snapshot_replicas(
        vec![FileStore::open_readonly(&b)?, FileStore::open_readonly(&a)?],
        1,
        &digest,
    )?;
    let mut reader =
        CollectionReader::open_snapshot(replicas, 1, OpenOptions::default(), |_, _| true)?;
    assert_eq!(reader.search(&Request::literal("needle"))?.total, count);
    Ok(())
}

#[test]
fn regroup_and_replicate_selected_keys() -> Result<(), Error> {
    use indicis::{Key, cluster_keys, replicate_pack};
    let src = tempfile::tempdir().expect("src");
    let path = src.path();
    packed_fixture(path)?;
    let digest = verify_snapshot(path, 2, || false)?.root_digest;
    let keys: Vec<_> = (0..12)
        .map(|i| Key {
            namespace: "n".into(),
            id: i.to_string(),
        })
        .collect();
    let mut reader = CollectionReader::open_snapshot(
        FileStore::open_readonly(path)?,
        2,
        OpenOptions::default(),
        |_, _| true,
    )?;
    assert!(matches!(
        cluster_keys(path, 1, &keys, 65536, || false),
        Err(Error::Expired)
    ));
    assert!(matches!(
        cluster_keys(path, 2, &keys, 1, || false),
        Err(Error::Limit)
    ));
    assert!(matches!(
        cluster_keys(path, 2, &keys, 65536, || true),
        Err(Error::Cancelled)
    ));
    let start = std::time::Instant::now();
    let name = cluster_keys(path, 2, &keys, 65536, || false)?;
    let elapsed = start.elapsed();
    assert_eq!(cluster_keys(path, 2, &keys, 65536, || false)?, name);
    assert_eq!(verify_snapshot(path, 2, || false)?.root_digest, digest);
    let a = tempfile::tempdir().expect("replica");
    let b = tempfile::tempdir().expect("replica");
    let start = std::time::Instant::now();
    for dir in [a.path(), b.path()] {
        replicate_pack(path, dir, &name, || false)?;
        assert_eq!(
            fs::read(dir.join(&name)).expect("copy"),
            fs::read(path.join(&name)).expect("source")
        );
    }
    println!("cluster={elapsed:?} replicas={:?}", start.elapsed());
    replicate_pack(path, a.path(), &name, || false)?;
    let replica = FileStore::open_readonly(a.path())?;
    let members = replica.list()?;
    let names: Vec<_> = members.iter().filter(|n| n.starts_with("block-")).collect();
    assert!(names.len() > 1);
    let original = FileStore::open_readonly(path)?;
    for n in names {
        assert_eq!(original.get(n)?, replica.get(n)?);
    }
    assert!(!a.path().join("commit-2").exists());
    let mut db = Database::open(FileStore::open(path)?, Options::default())?;
    db.collect(2, 1, true)?;
    drop(db);
    let names = original.list()?;
    indicis::compact_packs(path, &names, true, || false)?;
    assert!(
        reader
            .lookup_many_until(&keys, &[], || false)?
            .iter()
            .all(Option::is_some)
    );
    assert_eq!(verify_snapshot(path, 2, || false)?.root_digest, digest);
    fs::write(path.join(&name), b"corrupt").expect("corrupt");
    assert!(replicate_pack(path, a.path(), &name, || false).is_err());
    Ok(())
}

fn packed_fixture(path: &Path) -> Result<(), Error> {
    let scratch = tempfile::tempdir().expect("scratch");
    indicis::configure_block_rows(path, 4)?;
    import_stream(
        path,
        Weights::default(),
        [Ok(Record::new("n", "0", "old"))],
        scratch.path(),
        || false,
    )?;
    checkpoint(path, false)
}

fn fixture_root() -> std::path::PathBuf {
    std::env::var_os("INDICIS_PORTABLE_FIXTURE")
        .expect("fixture directory")
        .into()
}

#[test]
#[ignore = "produces the Linux fixture for the Windows job"]
fn portable_publish() -> Result<(), Error> {
    let src = tempfile::tempdir().expect("source");
    packed_fixture(src.path())?;
    let root = fixture_root();
    let dst = root.join("store");
    fs::create_dir_all(&dst).expect("destination");
    let digest = verify_snapshot(src.path(), 2, || false)?.root_digest;
    indicis::sync_snapshot(src.path(), &dst, 2, &digest, || false)?;
    assert!(dst.join("locator-").is_file());
    assert!(
        FileStore::open_readonly(&dst)?
            .list()?
            .iter()
            .any(|name| name.starts_with("bundle-"))
    );
    fs::write(root.join("digest"), digest).expect("digest");
    Ok(())
}

#[test]
#[ignore = "consumes the published Linux fixture"]
fn portable_resume() -> Result<(), Error> {
    let root = fixture_root();
    let path = root.join("store");
    let digest = fs::read_to_string(root.join("digest")).expect("digest");
    assert_eq!(verify_snapshot(&path, 2, || false)?.root_digest, digest);
    search(&path, 2, 128)?;
    let store = FileStore::open_readonly(&path)?;
    let lease = store.acquire_lease(2)?;
    assert_eq!(
        commit_ranges(
            &path,
            2,
            Changes {
                records: vec![Record::new("n", "0", "changed")],
                delete: vec![],
            },
            || false
        )?,
        3
    );
    let mut db = Database::open(FileStore::open(&path)?, Options::default())?;
    db.collect(3, 1, true)?;
    search(&path, 2, 128)?;
    drop(lease);
    db.collect(3, 1, true)?;
    drop(db);
    assert!(!path.join("commit-2").exists());
    indicis::compact_packs(&path, &store.list()?, true, || false)?;
    verify_snapshot(&path, 3, || false)?;
    search(&path, 3, 127)
}
