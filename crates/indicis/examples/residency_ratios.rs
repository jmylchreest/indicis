//! Measure `CollectionReader` across budget ratios (`0`, `< 1 block`, `> RAM`).
use indicis::{
    CollectionReader, Database, Engine, FileStore, MemoryBudget, OpenOptions, Options, Record,
    Request, Residency, Weights,
};
use std::{sync::Arc, time::Instant};

fn percentile(sorted: &[u128], num: usize, den: usize) -> u128 {
    let idx = sorted.len().saturating_mul(num).div_ceil(den);
    sorted[idx.clamp(1, sorted.len()) - 1]
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = FileStore::open(dir.path())?;
    let rows: Vec<Record> = (0..5_000)
        .map(|i| {
            let word = if i % 25 == 0 { "needle" } else { "haystack" };
            Record::new(
                if i % 2 == 0 { "ns-a" } else { "ns-b" },
                format!("{i:05}"),
                format!("{word} token{i} service alpha runtime"),
            )
        })
        .collect();
    let mut db = Database::import(store, Weights::default(), Options::default(), rows)?;
    let _gen2 = db.publish_directory(1)?;
    drop(db);

    let q = Request::literal("needle");
    let mut baseline_ids: Option<Vec<String>> = None;

    let cases = [
        ("lazy", Residency::Lazy, 0usize, false),
        ("sub-block", Residency::Budgeted, 4_096, false),
        ("budgeted-large", Residency::Budgeted, 16 << 20, false),
        ("full-all-engines", Residency::Full, 16 << 20, true),
    ];

    for (label, requested, budget, all_engines) in cases {
        let pool = Arc::new(MemoryBudget::new(32 << 20));
        let store = FileStore::open(dir.path())?;
        let t_open = Instant::now();
        let mut reader = CollectionReader::open(
            store,
            OpenOptions {
                residency: requested,
                engines: if all_engines {
                    vec![Engine::Trigram, Engine::Equality, Engine::Terms]
                } else {
                    Vec::new()
                },
                prepare: all_engines,
                budget,
                workspace: 4 << 20,
                shared: Some(pool.clone()),
            },
            |ns, _| ns == "ns-a",
        )?;
        let open_us = t_open.elapsed().as_micros();

        let t_first = Instant::now();
        let first = reader.search(&q)?;
        let first_us = t_first.elapsed().as_micros();
        let ids: Vec<String> = first.hits.iter().map(|h| h.id.clone()).collect();
        if let Some(ref want) = baseline_ids {
            assert_eq!(&ids, want, "parity mismatch in {label}");
        } else {
            baseline_ids = Some(ids);
        }
        assert_eq!(first.total, 100);

        let mut warm = Vec::with_capacity(51);
        for _ in 0..51 {
            let t = Instant::now();
            let r = reader.search(&q)?;
            warm.push(t.elapsed().as_micros());
            assert_eq!(r.total, 100);
        }
        warm.sort_unstable();

        let t_ref = Instant::now();
        let _gen = reader.refresh()?;
        let refresh_us = t_ref.elapsed().as_micros();
        let used_live = pool.used();
        drop(reader);
        let used_after_drop = pool.used();
        assert_eq!(used_after_drop, 0, "pool leak in {label}");

        println!(
            "{{\"mode\":\"{label}\",\"effective\":\"{:?}\",\"budget\":{budget},\"open_us\":{open_us},\"first_us\":{first_us},\"warm_p50_us\":{},\"warm_p95_us\":{},\"warm_p99_us\":{},\"refresh_us\":{refresh_us},\"pool_used_live\":{used_live},\"pool_used_after_drop\":{used_after_drop}}}",
            requested,
            percentile(&warm, 50, 100),
            percentile(&warm, 95, 100),
            percentile(&warm, 99, 100),
        );
    }
    Ok(())
}
