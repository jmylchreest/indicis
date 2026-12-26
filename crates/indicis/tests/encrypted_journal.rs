//! Host integration example. Only the host knows which batches are committed.
#![cfg(feature = "encrypted")]

use indicis::{
    Changes, Encrypted, Error, FileStore, Key, Order, Record, Request, Segment, Segments, Storage,
};
use tempfile::TempDir;
use zeroize::Zeroizing;

type Store = Encrypted<FileStore>;

fn cache_name(cache: &Store, batch: &str) -> String {
    // A replacement at the same journal position must miss the old cache.
    cache.block_id(format!("timeline-v1-{batch}").as_bytes())
}

#[derive(Clone, Copy)]
enum Verify {
    EveryBatch,
    OnCacheMiss,
}

fn reopen(
    committed: &[String],
    journal: &Store,
    cache: &mut Store,
    verify: Verify,
) -> Result<(Segments, usize), Error> {
    let mut view = Segments::default();
    let mut reads = 0;
    for batch in committed {
        let name = cache_name(cache, batch);
        let cached = cache
            .get(&name)
            .and_then(|bytes| Segment::read_from(bytes.as_slice()));
        let mut read = || {
            reads += 1;
            let bytes = journal.get(batch)?;
            if journal.block_id(&bytes) != *batch {
                return Err(Error::Invalid);
            }
            Ok(bytes)
        };
        let segment = if let Ok(segment) = cached {
            if matches!(verify, Verify::EveryBatch) {
                read()?;
            }
            segment
        } else {
            let bytes = read()?;
            let edits: Changes = serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)?;
            let segment = Segment::build(edits.records, edits.delete)?;
            // Cache persistence is optional. A damaged immutable object can
            // stay in place until the host retires the cache.
            let mut payload = Zeroizing::new(Vec::new());
            if segment.write_to(&mut *payload).is_ok() {
                let _ = cache.create(&name, &payload);
            }
            segment
        };
        // A later batch can replace or delete keys from earlier batches.
        view.append(segment)?;
    }
    Ok((view, reads))
}

fn open(dir: &TempDir, key: &[u8; 32]) -> Store {
    Encrypted::new(FileStore::open(dir.path()).expect("lease"), key).expect("keys")
}

fn master() -> Zeroizing<[u8; 32]> {
    let mut key = Zeroizing::new([0; 32]);
    getrandom::fill(&mut *key).expect("random master");
    key
}

fn append(store: &mut Store, edits: &Changes) -> String {
    let bytes = Zeroizing::new(serde_json::to_vec(edits).expect("encode"));
    let name = store.block_id(&bytes);
    store.create(&name, &bytes).expect("persist batch");
    name
}

fn command(id: &str, text: &str, time: i64) -> Record {
    let mut record = Record::new("writer", id, text);
    record.time = time;
    record
}

fn check(result: (Segments, usize), reads: usize, expected: &[&str]) {
    let (view, actual) = result;
    assert_eq!(actual, reads);
    let mut query = Request::literal("git");
    query.order = Order::Recent;
    let hits = view.recent(&query, |_, _| true, || false).expect("search");
    assert_eq!(hits.into_iter().map(|k| k.id).collect::<Vec<_>>(), expected);
}

#[test]
fn encrypted_history_survives_cache_loss() {
    let source = tempfile::tempdir().expect("journal");
    let derived = tempfile::tempdir().expect("cache");
    let source_key = master();
    let cache_key = master();
    let mut journal = open(&source, &source_key);
    let mut cache = open(&derived, &cache_key);
    let mut committed = vec![append(
        &mut journal,
        &Changes {
            records: vec![
                command("a", "git status", 1),
                command("b", "git log", 2),
                command("c", "git status", 3),
            ],
            delete: vec![],
        },
    )];
    check(
        reopen(&committed, &journal, &mut cache, Verify::OnCacheMiss).expect("cold"),
        1,
        &["c", "b", "a"],
    );

    committed.push(append(
        &mut journal,
        &Changes {
            records: vec![command("a", "pwd", 4), command("d", "git status", 5)],
            delete: vec![Key {
                namespace: "writer".into(),
                id: "b".into(),
            }],
        },
    ));
    // Simulate interruption after writing a batch but before advancing the host checkpoint.
    append(
        &mut journal,
        &Changes {
            records: vec![command("e", "git add", 6)],
            delete: vec![],
        },
    );
    drop(journal);
    drop(cache);

    let journal = open(&source, &source_key);
    let mut cache = open(&derived, &cache_key);
    let expected = ["d", "c"];
    check(
        reopen(&committed, &journal, &mut cache, Verify::OnCacheMiss).expect("tail"),
        1,
        &expected,
    );
    drop(cache);
    let mut cache = open(&derived, &cache_key);
    check(
        reopen(&committed, &journal, &mut cache, Verify::OnCacheMiss).expect("warm"),
        0,
        &expected,
    );
    let last = cache_name(&cache, &committed[1]);
    std::fs::write(derived.path().join(last), b"damaged").expect("damage cache");
    check(
        reopen(&committed, &journal, &mut cache, Verify::OnCacheMiss).expect("recover"),
        1,
        &expected,
    );
    drop(cache);
    derived.close().expect("discard cache");

    let fresh = tempfile::tempdir().expect("new cache");
    let mut cache = open(&fresh, &master());
    check(
        reopen(&committed, &journal, &mut cache, Verify::OnCacheMiss).expect("replay"),
        2,
        &expected,
    );
    // Never serve an earlier prefix if a required tombstone cannot be recovered.
    cache
        .remove(&cache_name(&cache, &committed[1]))
        .expect("evict tail");
    std::fs::write(source.path().join(&committed[1]), b"damaged").expect("damage source");
    assert!(matches!(
        reopen(&committed, &journal, &mut cache, Verify::OnCacheMiss),
        Err(Error::Invalid)
    ));
}

#[test]
fn replacement_at_same_position_invalidates_cached_history() {
    let source = tempfile::tempdir().expect("journal");
    let derived = tempfile::tempdir().expect("cache");
    let mut journal = open(&source, &master());
    let mut cache = open(&derived, &master());
    let mut checkpoint = Vec::new();
    for id in ["original", "replacement"] {
        let batch = append(
            &mut journal,
            &Changes {
                records: vec![command(id, "git status", 1)],
                delete: vec![],
            },
        );
        checkpoint = vec![batch];
        check(
            reopen(&checkpoint, &journal, &mut cache, Verify::OnCacheMiss).expect("new identity"),
            1,
            &[id],
        );
    }
    // An authenticated but incompatible segment must also fall back to the journal.
    let name = cache_name(&cache, &checkpoint[0]);
    cache.remove(&name).expect("retire");
    cache.create(&name, b"unsupported format").expect("cache");
    check(
        reopen(&checkpoint, &journal, &mut cache, Verify::OnCacheMiss).expect("rebuild"),
        1,
        &["replacement"],
    );
}

#[test]
fn strict_reopen_checks_the_journal_even_on_a_cache_hit() {
    let source = tempfile::tempdir().expect("journal");
    let derived = tempfile::tempdir().expect("cache");
    let mut journal = open(&source, &master());
    let mut cache = open(&derived, &master());
    let checkpoint = [append(
        &mut journal,
        &Changes {
            records: vec![command("a", "git status", 1)],
            delete: vec![],
        },
    )];
    for _ in 0..2 {
        check(
            reopen(&checkpoint, &journal, &mut cache, Verify::EveryBatch).expect("verify"),
            1,
            &["a"],
        );
    }
    std::fs::write(source.path().join(&checkpoint[0]), b"damaged").expect("damage source");
    check(
        reopen(&checkpoint, &journal, &mut cache, Verify::OnCacheMiss).expect("intact cache"),
        0,
        &["a"],
    );
    assert!(matches!(
        reopen(&checkpoint, &journal, &mut cache, Verify::EveryBatch),
        Err(Error::Invalid)
    ));
}
