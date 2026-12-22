//! Synthetic, private test data only. No cache files are accepted by production.
use super::{
    Acceleration, Arc, Chunk, Derived, Engine, Request, Resident, ResidentOptions, Weights,
};
use crate::{Batch, Record};
use sha2::{Digest, Sha256};
#[cfg(target_os = "linux")]
use std::time::Instant;
use std::{collections::BTreeMap, fs, hash::BuildHasher, io::Write, path::Path};

fn options() -> ResidentOptions {
    ResidentOptions {
        engines: vec![Engine::Trigram],
        trigram_fields: Vec::new(),
        prepare: false,
        budget: 128 << 20,
    }
}

fn fixture(n: usize, edited: bool, policy: bool) -> Resident {
    let mut weights = Weights::default();
    if policy {
        weights.policy = Some(
            serde_json::from_value(
                serde_json::json!({"text":{"kind":"text","analyzer":"identifier-1"}}),
            )
            .expect("changed policy"),
        );
    }
    let records = (0..n)
        .map(|i| {
            let text = if edited && i == 0 {
                "EditedSource".into()
            } else {
                format!(
                    "GetContainingSymbol{i:06} from package service{:03}",
                    i % 100
                )
            };
            Record::new("symbols", format!("{i:06}"), text)
        })
        .collect();
    Resident::from_batch(Batch {
        version: 1,
        records,
        weights,
        queries: vec![],
    })
    .expect("authorized symbols")
}

fn identity(c: &Chunk, w: &Weights, scope: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(serde_json::to_vec(&("synthetic-symbols", scope, w, options())).expect("profile"));
    for i in 0..c.rows.len() {
        let r = c.row(i);
        for field in [r.namespace, r.id, r.text] {
            h.update(field.len().to_le_bytes());
            h.update(field.as_bytes());
        }
    }
    h.finalize().into()
}

// RandomState is per process. Persist the original trigram and rehash
// it when constructing the new snapshot, never store Rust hash values.
fn encode(c: &Chunk, w: &Weights, scope: &str) -> Vec<u8> {
    assert!(w.policy.is_none() && w.fields.len() == 1 && w.fields["text"] > 0.);
    let mut lists: BTreeMap<&[u8], Vec<u16>> = BTreeMap::new();
    for i in 0..c.rows.len() {
        let id = u16::try_from(i).expect("chunk index");
        for gram in c.row(i).text.as_bytes().windows(3) {
            let list = lists.entry(gram).or_default();
            if list.last() != Some(&id) {
                list.push(id);
            }
        }
    }
    let mut data = vec![1];
    data.extend(identity(c, w, scope));
    for (gram, list) in lists {
        data.extend(gram);
        data.extend(
            u16::try_from(list.len())
                .expect("chunk count")
                .to_le_bytes(),
        );
        for i in list {
            data.extend(i.to_le_bytes());
        }
    }
    data.extend(crc32fast::hash(&data).to_le_bytes());
    data
}

fn restore(data: &[u8], c: &Chunk, w: &Weights, scope: &str) -> Option<Derived> {
    let (body, crc) = data.split_at_checked(data.len().checked_sub(4)?)?;
    if body.first() != Some(&1)
        || body.get(1..33)? != identity(c, w, scope)
        || crc32fast::hash(body).to_le_bytes() != crc
    {
        return None;
    }
    let mut out = Derived::default();
    let budget = options().budget;
    out.charge(size_of::<Derived>(), budget)?;
    let mut input = &body[33..];
    while !input.is_empty() {
        let (header, rest) = input.split_at_checked(5)?;
        let n = usize::from(u16::from_le_bytes([header[3], header[4]]));
        if n == 0 || n > c.rows.len() {
            return None;
        }
        let (bytes, tail) = rest.split_at_checked(2 * n)?;
        let key = out.hash.hash_one((0usize, &header[..3]));
        let mut ids = Vec::with_capacity(n);
        for &pair in bytes.as_chunks::<2>().0 {
            let id = u16::from_le_bytes(pair);
            if usize::from(id) >= c.rows.len() || ids.last().is_some_and(|prev| *prev >= id) {
                return None;
            }
            ids.push(id);
        }
        out.charge(96 + 4 * n, budget)?;
        if out.lists.insert(key, ids).is_some() {
            return None;
        }
        input = tail;
    }
    Some(out)
}

fn reload(raw: &Resident, dir: &Path, scope: &str) -> Resident {
    let mut seeded = raw.clone();
    let chunks = raw
        .parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let data = fs::read(dir.join(i.to_string())).ok()?;
            restore(&data, &p.chunk, &raw.weights, scope).map(Arc::new)
        })
        .collect();
    seeded.acceleration = Arc::new(Acceleration {
        options: options(),
        chunks,
        ..Acceleration::default()
    });
    // The standard reuse path enforces the snapshot budget and fills misses.
    seeded.configured(options()).expect("rebuild")
}

fn publish(raw: &Resident, dir: &Path, scope: &str) {
    for (i, p) in raw.parts.iter().enumerate() {
        let data = encode(&p.chunk, &raw.weights, scope);
        let mut staged = tempfile::NamedTempFile::new_in(dir).expect("stage");
        staged.write_all(&data).expect("write");
        staged.as_file().sync_all().expect("flush");
        staged.persist(dir.join(i.to_string())).expect("replace");
    }
}

fn parity(raw: &Resident, dir: &Path, scope: &str, reused: usize) {
    let hot = reload(raw, dir, scope);
    assert_eq!(hot.acceleration.reused, reused);
    let clean = raw.configured(options()).expect("rebuild");
    for text in [
        "GetContainingSymbol000000",
        "EditedSource",
        "004501",
        "service099",
        "missing",
        "x",
    ] {
        let q = Request::literal(text);
        let results =
            |r: &Resident| serde_json::to_vec(&r.search(&q).expect("search")).expect("JSON");
        assert_eq!(results(&hot), results(&clean), "{text}");
        assert_eq!(results(&hot), results(raw), "{text}");
    }
}

#[test]
fn restart_and_invalidation() {
    let tmp = tempfile::tempdir().expect("private cache");
    let dir = tmp.path();
    let raw = fixture(5164, false, false);
    publish(&raw, dir, "scope-a");
    let restarted = fixture(5164, false, false);
    parity(&restarted, dir, "scope-a", 2);
    parity(&fixture(5164, true, false), dir, "scope-a", 1);
    parity(&fixture(5164, false, true), dir, "scope-a", 0);
    parity(&restarted, dir, "scope-b", 0);
    let file = dir.join("0");
    let original = fs::read(&file).expect("cache");
    {
        let mut interrupted = tempfile::NamedTempFile::new_in(dir).expect("stage");
        interrupted
            .write_all(&original[..33])
            .expect("partial write");
    }
    assert_eq!(fs::read_dir(dir).expect("dir").count(), 2);
    parity(&restarted, dir, "scope-a", 2);
    for offset in [0, original.len() - 1] {
        let mut corrupt = original.clone();
        corrupt[offset] ^= 1;
        fs::write(&file, corrupt).expect("corrupt");
        parity(&restarted, dir, "scope-a", 1);
    }
    fs::write(file, &original[..33]).expect("truncate");
    parity(&restarted, dir, "scope-a", 1);
    tmp.close().expect("cleanup");
}

#[cfg(target_os = "linux")]
fn sample(n: usize, mode: &str, dir: &Path, pass: usize) {
    let start = Instant::now();
    let raw = fixture(n, false, false);
    let base = start.elapsed().as_micros();
    let mut hot = match mode {
        "reload" => reload(&raw, dir, "scope-a"),
        "rebuild" => raw.configured(options()).expect("rebuild"),
        "lazy" => raw.clone(),
        _ => panic!("invalid mode"),
    };
    let open = start.elapsed().as_micros();
    let q = Request::literal("GetContainingSymbol000000");
    let first = Instant::now();
    if mode == "lazy" {
        hot = raw.configured(options()).expect("lazy");
    }
    let hits = hot.search(&q).expect("first query");
    let query = first.elapsed().as_micros();
    assert_eq!(hits.total, 1);
    assert_eq!(hits.hits[0].id, "000000");
    if mode == "reload" {
        assert_eq!(hot.acceleration.reused, raw.parts.len());
    }
    let status = fs::read_to_string("/proc/self/status").expect("RSS");
    let rss = status
        .lines()
        .find(|s| s.starts_with("VmRSS:"))
        .expect("VmRSS")
        .split_whitespace()
        .nth(1)
        .expect("KiB");
    println!("sample,{n},{mode},{pass},{base},{open},{query},{rss}");
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "explicit synthetic restart benchmark"]
fn measure_restarts() {
    use std::{env, process::Command};
    if let Ok(dir) = env::var("INDICIS_SYNTHETIC_RESTART") {
        let n = env::var("INDICIS_TEST_ROWS")
            .expect("size")
            .parse()
            .expect("number");
        let mode = env::var("INDICIS_TEST_MODE").expect("mode");
        for pass in 0..2 {
            sample(n, &mode, Path::new(&dir), pass);
        }
        return;
    }
    for n in [5164, 20000, 80000] {
        let dir = tempfile::tempdir().expect("scratch");
        let raw = fixture(n, false, false);
        let start = Instant::now();
        publish(&raw, dir.path(), "scope-a");
        let write = start.elapsed().as_micros();
        let bytes: u64 = fs::read_dir(dir.path())
            .expect("dir")
            .map(|f| f.expect("entry").metadata().expect("metadata").len())
            .sum();
        println!("cache,{n},{write},{bytes}");
        for _ in 0..3 {
            for mode in ["rebuild", "lazy", "reload"] {
                let status = Command::new(env::current_exe().expect("test executable"))
                    .args(["measure_restarts", "--ignored", "--nocapture"])
                    .env("INDICIS_SYNTHETIC_RESTART", dir.path())
                    .env("INDICIS_TEST_ROWS", n.to_string())
                    .env("INDICIS_TEST_MODE", mode)
                    .status()
                    .expect("worker");
                assert!(status.success());
            }
        }
    }
}
