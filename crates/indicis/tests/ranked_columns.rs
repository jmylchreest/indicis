//! Differential checks for independently encoded ranked string columns.
#![cfg(feature = "durable")]

use indicis::{
    Changes, Database, Error, FileStore, Index, Key, Options, PageOptions, PagedReader, Record,
    Request, Weights, configure_compact_columns,
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

fn schema() -> Weights {
    serde_json::from_str(
        r#"{
        "fields":{"text":1,"sig":2},
        "policy":{
            "text":{"kind":"text","highlight":true,"project":true},
            "sig":{"kind":"text","highlight":true,"project":true},
            "path":{"kind":"path","filter":true,"project":true},
            "lang":{"kind":"keyword","aggregate":true,"project":true},
            "kind":{"kind":"keyword","aggregate":true,"filter":true,"project":true},
            "doc":{"kind":"keyword","filter":true,"project":true},
            "def":{"kind":"keyword","project":true},
            "line":{"kind":"integer","aggregate":true,"project":true},
            "data":{"kind":"bytes","project":true}
        }
    }"#,
    )
    .expect("schema")
}

// One bucket lets a small fixture exercise real, full-sized blocks. A fresh
// import of 4,160 rows packs a 64-row prefix and a 4,096-row block.
fn ids() -> impl Iterator<Item = String> {
    (0_u64..)
        .map(|n| format!("{:016X}{:010x}", n.wrapping_mul(0x9e37_79b9_7f4a_7c15), n))
        .filter(|id| {
            Sha256::new()
                .chain_update(4_u64.to_le_bytes())
                .chain_update(b"code")
                .chain_update(id)
                .finalize()[0]
                .trailing_zeros()
                >= 5
        })
}

fn reader(path: &Path) -> Result<PagedReader<FileStore>, Error> {
    PagedReader::open(
        FileStore::open_readonly(path)?,
        PageOptions {
            cache: 8 << 20,
            workspace: 8 << 20,
            shared: None,
        },
    )
}

fn fixture() -> Vec<Record> {
    let mut rows = ids()
        .take(544)
        .enumerate()
        .map(|(i, id)| {
            let mut r = Record::new(
                "code",
                id,
                if i % 17 == 0 {
                    "保存 schedule Ω"
                } else {
                    "worker"
                },
            );
            r.fields
                .insert("path".into(), format!("core/{}/文件.rs", i / 32));
            r.fields
                .insert("kind".into(), ["fn", "var", "fn"][i % 3].into());
            r.fields.insert("lang".into(), "rs".into());
            if i % 29 == 0 {
                r.fields.insert("sig".into(), "fn schedule()".into());
            }
            match i % 4 {
                0 => {
                    r.fields.insert("doc".into(), String::new());
                }
                1 => {
                    r.fields.insert("doc".into(), format!("条目 {i}"));
                }
                2 => {
                    r.nulls.insert("doc".into());
                }
                _ => {}
            }
            r.numbers
                .insert("line".into(), i64::try_from(i + 1).expect("line"));
            if i % 73 == 0 {
                r.blobs.insert("data".into(), vec![0, 255, 1]);
            }
            r
        })
        .collect::<Vec<_>>();
    for id in ["000abC", "000AbC", "000abC😀", "é\0test"] {
        rows.push(Record::new("code", id, "保存 schedule Ω"));
    }
    rows
}

fn key(r: &Record) -> Key {
    Key {
        namespace: r.namespace.clone(),
        id: r.id.clone(),
    }
}

fn check_generation(path: &Path, rows: &[Record], compact: bool) -> Result<(), Error> {
    let mut db = Database::open(FileStore::open(path)?, Options::default())?;
    let mut oracle = Index::new(schema())?;
    let mut expected = BTreeMap::new();
    for r in rows {
        assert!(expected.insert(&r.id, serde_json::json!(r)).is_none());
        oracle.upsert(r.clone())?;
    }
    assert_eq!(db.verify()?, rows.len());
    let generation = db.generation();
    let contract = indicis::describe_snapshot(path, generation, "columns", None, || false)?;
    assert_eq!(contract.required.iter().any(|f| f == "irb7"), compact);
    db.walk_records(
        generation,
        || false,
        |r| {
            assert_eq!(expected.remove(&r.id), Some(serde_json::json!(r)));
            Ok(())
        },
    )?;
    assert!(expected.is_empty());
    drop(db);
    let mut projected = Request::literal("schedule");
    projected.highlight = true;
    projected.select = ["text", "sig", "lang", "kind", "doc", "line", "data", "path"]
        .map(String::from)
        .into();
    projected.limit = 11;
    projected.offset = 3;
    let grouped: Request = serde_json::from_str(
        r#"{
        "text":"worker","filter":{"eq":["kind","fn"]},"group":"kind",
        "facets":["lang","kind"],"aggregate":{"by":["kind"],"metric":"line"},
        "select":["path","doc"],"limit":7
    }"#,
    )
    .expect("aggregate");
    let mut missing = Request::literal("worker");
    missing.filter = indicis::Filter::Missing("doc".into());
    let mut r = reader(path)?;
    for q in [projected, grouped, missing, Request::literal("Ω")] {
        let mut want = oracle.search(&q, |_, _| true)?;
        assert!(want.total > 0);
        if q.highlight {
            assert!(want.hits.iter().any(|hit| !hit.spans.is_empty()));
            assert!(
                want.hits
                    .windows(2)
                    .any(|w| w[0].score.to_bits() == w[1].score.to_bits())
            );
        }
        want.generation = generation;
        for _ in 0..2 {
            let got = r.search_until(&q, |_, _| true, || false)?;
            assert_eq!(serde_json::json!(got), serde_json::json!(want));
        }
    }
    Ok(())
}

#[test]
fn mixed_generations_match_scan_and_walk() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("store");
    let path = dir.path();
    let mut rows = fixture();
    let opts = Options {
        compression: 0,
        cache_blocks: 0,
    };
    let open = || FileStore::open(path);
    let mut db = Database::import(open()?, schema(), opts, rows.clone())?;
    db.publish_weighted_pages(1, 32)?;
    drop(db);
    check_generation(path, &rows, false)?;
    configure_compact_columns(path, true)?;
    let delete = key(&rows.remove(3));
    let mut replacement = rows[73].clone();
    replacement
        .fields
        .insert("sig".into(), "fn schedule()".into());
    rows[73] = replacement.clone();
    let mut db = Database::open(open()?, opts)?;
    db.commit(
        db.generation(),
        Changes {
            records: vec![replacement],
            delete: vec![delete],
        },
    )?;
    drop(db);
    check_generation(path, &rows, true)?;
    let mut db = Database::open(open()?, opts)?;
    db.compact(db.generation())?;
    db.publish_weighted_pages(db.generation(), 32)?;
    drop(db);
    configure_compact_columns(path, false)?;
    check_generation(path, &rows, true)?;
    let mut db = Database::open(open()?, opts)?;
    db.compact(db.generation())?;
    drop(db);
    check_generation(path, &rows, false)
}

#[cfg(any(feature = "encrypted", feature = "providers"))]
#[test]
fn storage_adapters_preserve_the_file_layout() -> Result<(), Error> {
    fn check(store: &impl indicis::Storage) -> Result<(), Error> {
        assert!(store.compact_columns()?);
        assert_eq!(store.block_row_limit()?, 8);
        Ok(())
    }

    let dir = tempfile::tempdir().expect("store");
    indicis::configure_block_rows(dir.path(), 8)?;
    configure_compact_columns(dir.path(), true)?;
    let open = || FileStore::open(dir.path());
    #[cfg(feature = "providers")]
    check(&indicis::providers::Objects::new(open()?))?;
    #[cfg(feature = "encrypted")]
    check(&indicis::Encrypted::new(open()?, &[1; 32])?)?;
    Ok(())
}

#[test]
fn range_projection_preserves_missing_null_empty_and_order() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    let rows = fixture();
    configure_compact_columns(dir.path(), true)?;
    indicis::import_stream(
        dir.path(),
        schema(),
        rows.iter().cloned().map(Ok),
        tmp.path(),
        || false,
    )?;
    let keys = [543, 542, 540, 541, 543].map(|i| key(&rows[i]));
    let mut reader = indicis::CollectionReader::open(
        FileStore::open_readonly(dir.path())?,
        indicis::OpenOptions::default(),
        |_, _| true,
    )?;
    let fields = ["doc".to_string()];
    let got = reader.lookup_many_until(&keys, &fields, || false)?;
    assert_eq!(
        serde_json::json!(got),
        serde_json::json!([{},{"doc":null},{"doc":""},{"doc":"条目 541"},{}])
    );
    Ok(())
}

#[cfg(target_os = "linux")]
mod probe {
    use super::*;
    use std::{env, fs, time::Instant};

    #[cfg(feature = "lz4")]
    #[test]
    #[ignore = "compare a canonical decimal ID prototype with borrowed fixed-width bytes"]
    fn decimal_ids() {
        // A 26-digit unsigned integer fits in 87 bits. This prototype is
        // deliberately limited to canonical ASCII, with leading zeros kept.
        for shuffled in [false, true] {
            let mut fixed = vec![1, 26];
            let mut packed = vec![26];
            for i in 0..4096_u128 {
                let n = if shuffled {
                    i.wrapping_mul(64_230_999_324_282_468_131_211_349) % 10_u128.pow(26)
                } else {
                    i
                };
                fixed.extend_from_slice(format!("{n:026}").as_bytes());
                packed.extend_from_slice(&n.to_le_bytes()[..11]);
            }
            for (text, bytes) in fixed[2..]
                .as_chunks::<26>()
                .0
                .iter()
                .zip(packed[1..].as_chunks::<11>().0)
            {
                let mut number = [0_u8; 16];
                number[..11].copy_from_slice(bytes);
                assert_eq!(
                    text,
                    format!("{:026}", u128::from_le_bytes(number)).as_bytes()
                );
            }
            for data in [&fixed, &packed] {
                let mut buffer = vec![0; lz4_flex::block::get_maximum_output_size(data.len())];
                let stored = lz4_flex::block::compress_into(data, &mut buffer).expect("lz4") + 8;
                println!("shuffled={shuffled} bytes={} lz4={stored}", data.len());
            }
        }
    }

    fn records(shape: &str, n: usize) -> Vec<Record> {
        ids()
            .take(n)
            .enumerate()
            .map(|(i, id)| {
                let text = if i + 1 == n {
                    "schedule".into()
                } else if shape == "unique" {
                    format!("worker{i:04x}")
                } else {
                    "worker".to_owned()
                };
                let mut row = Record::new("code", id, text);
                row.time = i64::try_from(n - i).expect("timestamp");
                let group = if n == 32 { 4 } else { 32 };
                let p = match shape {
                    "runs" => i / group,
                    "shuffled" => (i * 73 % n) / group,
                    "unique" => i,
                    _ => panic!("expected runs, shuffled or unique"),
                };
                let mut set = |key: &str, v: &str| {
                    row.fields.insert(
                        key.into(),
                        if shape == "unique" {
                            format!("{i:04x}{v}")
                        } else {
                            v.to_owned()
                        },
                    );
                };
                set("path", &format!("src/io/{p:04}.c"));
                set("kind", ["fn", "var", "type", "fn"][p % 4]);
                set("lang", "c");
                set("sig", if i % 8 == 0 { "void()" } else { "" });
                set("doc", if i % 16 == 0 { "é" } else { "" });
                if i % 7 != 0 {
                    set("def", "");
                }
                row
            })
            .collect()
    }

    fn store_bytes(path: &Path) -> u64 {
        fs::read_dir(path)
            .expect("directory")
            .map(|item| item.expect("entry").metadata().expect("metadata"))
            .filter(fs::Metadata::is_file)
            .map(|meta| meta.len())
            .sum()
    }

    // The optional catalogue is also a block-* object. Count only primary blocks.
    fn primary_bytes(path: &Path, n: usize) -> u64 {
        let bytes = fs::read(path.join("commit-1")).expect("manifest");
        let root: serde_json::Value = serde_json::from_slice(&bytes[32..]).expect("manifest");
        let blocks = root["blocks"]["0"].as_array().expect("bucket");
        assert_eq!(blocks.len(), if n == 4160 { 2 } else { 1 });
        assert_eq!(blocks.last().expect("block")["count"], n.min(4096));
        blocks
            .iter()
            .map(|b| {
                path.join(b["name"].as_str().expect("name"))
                    .metadata()
                    .expect("block")
                    .len()
            })
            .sum()
    }

    fn cpu_ns() -> u64 {
        fs::read_to_string("/proc/thread-self/schedstat")
            .expect("thread CPU")
            .split_whitespace()
            .next()
            .expect("time")
            .parse()
            .expect("number")
    }

    fn p95(mut samples: Vec<u128>) -> u128 {
        samples.sort_unstable();
        samples[(samples.len() * 95).div_ceil(100) - 1]
    }

    #[test]
    #[ignore = "v4 range lookup, see docs/ranked-columns-bench.md"]
    fn point() -> Result<(), Error> {
        let compact: bool = env::var("COMPACT")
            .expect("COMPACT")
            .parse()
            .expect("boolean");
        let dir = tempfile::tempdir().expect("store");
        let tmp = tempfile::tempdir().expect("scratch");
        let path = dir.path();
        configure_compact_columns(path, compact)?;
        let rows = records("shuffled", 4096);
        let last = rows.last().expect("late record");
        let target = key(last);
        let fields = ["path".to_string()];
        let expected = serde_json::json!({"path":last.fields["path"]});
        indicis::import_stream_with_leaf_rows(
            path,
            schema(),
            rows.into_iter().map(Ok),
            tmp.path(),
            4096,
            || false,
        )?;
        let mut cold = Vec::new();
        let mut warm = Vec::new();
        for _ in 0..31 {
            let mut r = indicis::CollectionReader::open(
                FileStore::open_readonly(path)?,
                indicis::OpenOptions {
                    residency: indicis::Residency::Budgeted,
                    budget: 8 << 20,
                    ..Default::default()
                },
                |_, _| true,
            )?;
            for times in [&mut cold, &mut warm] {
                let start = Instant::now();
                let actual = r.lookup_until(&target, &fields, || false)?;
                times.push(start.elapsed().as_nanos());
                assert_eq!(serde_json::json!(actual), expected);
            }
        }
        println!(
            "{}",
            serde_json::json!({"compact":compact,"point_cold_ns":p95(cold),"point_warm_ns":p95(warm),"codec":Options::DEFAULT_COMPRESSION})
        );
        Ok(())
    }

    fn queries(path: &Path, expected: &Record) -> Result<(u128, u128, u64), Error> {
        let mut q = Request::literal("schedule");
        q.select.insert("path".into());
        let mut cold = Vec::new();
        let mut warm = Vec::new();
        let mut decoded = 0;
        for _ in 0..31 {
            let mut r = reader(path)?;
            for times in [&mut cold, &mut warm] {
                let start = Instant::now();
                let result = r.search_until(&q, |_, _| true, || false)?;
                times.push(start.elapsed().as_nanos());
                assert_eq!(result.total, 1);
                assert_eq!(result.hits[0].id, expected.id);
                assert_eq!(
                    serde_json::json!(result.hits[0].fields["path"]),
                    expected.fields["path"]
                );
            }
            decoded = r.stats().decoded;
        }
        Ok((p95(cold), p95(warm), decoded))
    }

    #[test]
    #[ignore = "run one configuration per process, see docs/ranked-columns-bench.md"]
    fn measure() -> Result<(), Error> {
        let shape = env::var("SHAPE").expect("SHAPE");
        let n = env::var("ROWS").expect("ROWS").parse().expect("count");
        let codec = env::var("CODEC").expect("CODEC");
        let compression = match codec.as_str() {
            "raw" => 0,
            "lz4" => Options::LZ4,
            "gzip" => 1,
            _ => panic!("expected raw, lz4 or gzip"),
        };
        let compact: bool = env::var("COMPACT")
            .expect("COMPACT")
            .parse()
            .expect("boolean");
        let dir = tempfile::tempdir().expect("store");
        let path = dir.path();
        configure_compact_columns(path, compact)?;
        let rows = records(&shape, n);
        let last = rows[n - 1].clone();
        let mut edit = rows[n / 2].clone();
        edit.fields.insert("doc".into(), "revised".into());
        let changes = Changes {
            records: vec![edit],
            delete: vec![],
        };
        let opts = Options {
            compression,
            cache_blocks: 0,
        };
        let store = FileStore::open(path)?;
        let weights = schema();
        let cpu = cpu_ns();
        let start = Instant::now();
        let db = Database::import(store, weights, opts, rows)?;
        let build_ns = start.elapsed().as_nanos();
        let build_cpu = cpu_ns() - cpu;
        drop(db);
        let before = store_bytes(path);
        let blocks = primary_bytes(path, n);
        let (cold, warm, decoded) = queries(path, &last)?;
        let mut db = Database::open(FileStore::open(path)?, opts)?;
        let start = Instant::now();
        let generation = db.commit(1, changes)?;
        let edit_ns = start.elapsed().as_nanos();
        let edited = store_bytes(path);
        let cpu = cpu_ns();
        let start = Instant::now();
        let final_gen = db.compact(generation)?;
        let compact_ns = start.elapsed().as_nanos();
        let compact_cpu = cpu_ns() - cpu;
        let after = store_bytes(path);
        db.collect(final_gen, 1, true)?;
        assert_eq!(db.verify()?, n);
        let retained = store_bytes(path);
        let status = fs::read_to_string("/proc/self/status").expect("process counters");
        let rss: u64 = status
            .lines()
            .find_map(|line| line.strip_prefix("VmHWM:"))
            .expect("peak")
            .split_whitespace()
            .next()
            .expect("value")
            .parse()
            .expect("KiB");
        println!(
            "{}",
            serde_json::json!({
                "shape":shape,"rows":n,"codec":codec,"compact":compact,"build_ns":build_ns,
                "build_cpu_ns":build_cpu,"blocks":blocks,"total":before,"cold_ns":cold,"warm_ns":warm,
                "decoded":decoded,"edit_ns":edit_ns,"edit_bytes":edited-before,
                "compact_ns":compact_ns,"compact_cpu_ns":compact_cpu,
                "compact_bytes":after-edited,"retained":retained,"rss_kib":rss,
            })
        );
        Ok(())
    }
}
