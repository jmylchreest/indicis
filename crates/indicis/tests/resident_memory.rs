//! Shared charges must survive view replacement until the last reader exits.
use indicis::{
    Batch, Engine, MemoryBudget, Record, Request, Resident, ResidentOptions, Selection, Weights,
};
use std::sync::Arc;
fn base() -> Resident {
    Resident::from_batch(Batch {
        version: 1,
        queries: vec![],
        records: vec![Record::new("n", "id", "needle")],
        weights: Weights::default(),
    })
    .expect("base")
}
fn options() -> ResidentOptions {
    ResidentOptions {
        trigram_fields: Vec::new(),
        engines: vec![Engine::Trigram],
        prepare: false,
        budget: 65536,
    }
}
#[test]
fn last_reader_releases_charge() {
    let cost = base()
        .configured(options())
        .expect("cost")
        .memory()
        .postings;
    assert!(cost > 0);
    let shared = Arc::new(MemoryBudget::new(cost));
    let a = base()
        .with_budget(shared.clone())
        .configured(options())
        .expect("view");
    let pinned = a.clone();
    assert_eq!(pinned.memory().shared_derived, cost);
    let b = base().with_budget(shared.clone());
    let cold = a.configured(ResidentOptions::default()).expect("evict");
    drop(a);
    assert_eq!(shared.used(), cost);
    let q = Request::literal("needle");
    let forced = Selection {
        engines: vec![Engine::Trigram],
        ..Selection::default()
    };
    assert!(
        b.configured(options())
            .expect("budget")
            .explain(&q, &forced)
            .is_err()
    );
    assert_eq!(cold.search(&q).expect("fallback").total, 1);
    drop(pinned);
    assert_eq!(shared.used(), 0);
    let hot = b.configured(options()).expect("re-enable");
    assert!(hot.explain(&q, &forced).is_ok());
    assert!(hot.memory().base > 0);
    drop(hot);
    assert_eq!(shared.used(), 0);
}

#[test]
fn category_limits_preserve_exact_fallback() {
    let raw = base();
    let cost = raw.configured(options()).expect("cost").memory().postings;
    for (retained, derived, expected) in [(cost, 0, 0), (0, cost, 0), (cost, cost, cost)] {
        let pool = Arc::new(MemoryBudget::with_limits(indicis::ResourceLimits {
            retained,
            static_cache: 0,
            derived,
            queries: None,
        }));
        let hot = raw
            .with_budget(pool.clone())
            .configured(options())
            .expect("view");
        assert_eq!(pool.usage().derived, expected);
        assert_eq!(pool.used(), expected);
        let q = Request::literal("needle");
        assert_eq!(hot.search(&q).expect("exact").hits.len(), 1);
        drop(hot);
        assert_eq!(pool.usage(), indicis::ResourceUsage::default());
    }
}

#[test]
fn database_resident_with_selective_and_all_engines_reuses_derived_on_refresh() {
    use indicis::{Changes, Database, FileStore, Options};
    let dir = tempfile::tempdir().expect("dir");
    let store = FileStore::open(dir.path()).expect("store");
    let rows: Vec<Record> = (0..100)
        .map(|i| {
            let word = if i % 10 == 0 { "needle" } else { "haystack" };
            let mut r = Record::new(
                if i % 2 == 0 { "ns-a" } else { "ns-b" },
                format!("{i:03}"),
                format!("{word} token{i} common"),
            );
            r.tags.insert("kind".into(), vec!["doc".into()]);
            r
        })
        .collect();
    let mut db =
        Database::import(store, Weights::default(), Options::default(), rows).expect("import");
    let pool = Arc::new(MemoryBudget::new(4 << 20));

    let mut all = db
        .resident_with(
            ResidentOptions::all(4 << 20),
            Some(pool.clone()),
            |ns, _| ns == "ns-a",
        )
        .expect("resident_with all");
    let all_derived = pool.usage().derived;
    assert!(all_derived > 0);
    assert!(all.memory().prepared > 0);

    let q = Request::literal("needle");
    let mut diag_all = indicis::Diagnostics::default();
    let res_all = all
        .search_with(&q, &Selection::default(), Some(&mut diag_all))
        .expect("search all");
    assert_eq!(res_all.total, 10);
    assert!(diag_all.engines.contains(&Engine::Trigram));

    // Switch to selective trigram-only configuration on a second view sharing the pool.
    let trigram_only = db
        .resident_with(
            ResidentOptions::with_engines([Engine::Trigram], 4 << 20),
            Some(pool.clone()),
            |ns, _| ns == "ns-a",
        )
        .expect("resident_with trigram");
    assert_eq!(trigram_only.memory().prepared, 0);
    let res_tri = trigram_only.search(&q).expect("search trigram");
    assert_eq!(res_tri.total, res_all.total);

    // Tight budget preserves exact results via fallback without truncation.
    let tight = db
        .resident_with(ResidentOptions::all(1), Some(pool.clone()), |ns, _| {
            ns == "ns-a"
        })
        .expect("resident_with tight");
    assert_eq!(tight.search(&q).expect("exact tight").total, 10);
    drop(tight);
    drop(trigram_only);

    // Refreshing after a 1-row commit reuses unchanged primary chunks and derived data.
    let _gen2 = db
        .commit(
            1,
            Changes {
                records: vec![Record::new("ns-a", "new", "needle brandnew")],
                delete: Vec::new(),
            },
        )
        .expect("commit");
    let reused = db.refresh(&mut all, |ns, _| ns == "ns-a").expect("refresh");
    assert!(reused > 0);
    let mut diag_after = indicis::Diagnostics::default();
    let after = all
        .search_with(&q, &Selection::default(), Some(&mut diag_after))
        .expect("after refresh");
    assert_eq!(after.total, 11);
    assert!(diag_after.generation >= 2);
    drop(all);
    assert_eq!(pool.usage(), indicis::ResourceUsage::default());
}

#[test]
fn resident_offload_spills_reloads_reuses_and_cleans_up() {
    use indicis::{Changes, Database, FileStore, OffloadOptions, OffloadPool, Options};
    let db_dir = tempfile::tempdir().expect("db dir");
    let spill_dir = tempfile::tempdir().expect("spill dir");
    let rows: Vec<Record> = (0..120)
        .map(|i| {
            let word = if i % 15 == 0 { "needle" } else { "haystack" };
            let mut r = Record::new(
                if i % 2 == 0 { "ns-a" } else { "ns-b" },
                format!("{i:04}"),
                format!("{word} token{i} runtime"),
            );
            r.tags.insert("kind".into(), vec!["doc".into()]);
            r
        })
        .collect();
    let mut db = Database::import(
        FileStore::open(db_dir.path()).expect("store"),
        Weights::default(),
        Options::default(),
        rows,
    )
    .expect("import");

    let offload = OffloadPool::new(OffloadOptions {
        dir: spill_dir.path().to_path_buf(),
        max_bytes: 16 << 20,
    })
    .expect("offload pool");

    // Zero RAM budget forces every derived chunk to offload to private scratch storage.
    let mut spilled = db
        .resident(|ns, _| ns == "ns-a")
        .expect("base")
        .with_offload(offload.clone())
        .configured(ResidentOptions::all(0))
        .expect("configure offload");
    let mem = spilled.memory();
    assert_eq!(mem.postings, 0);
    assert_eq!(mem.prepared, 0);
    assert!(mem.offloads > 0);
    assert!(mem.offload_bytes > 0);
    assert_eq!(mem.offload_fallbacks, 0);

    // Query reloads offloaded chunks and preserves exact parity with scan.
    let q = Request::literal("needle");
    let mut diag = indicis::Diagnostics::default();
    let res = spilled
        .search_with(&q, &Selection::default(), Some(&mut diag))
        .expect("search spilled");
    let scan_res = spilled
        .search_with(
            &q,
            &Selection {
                engines: vec![Engine::Scan],
                ..Selection::default()
            },
            None,
        )
        .expect("search scan");
    assert_eq!(res.total, scan_res.total);
    assert_eq!(
        res.hits.iter().map(|h| &h.id).collect::<Vec<_>>(),
        scan_res.hits.iter().map(|h| &h.id).collect::<Vec<_>>()
    );
    assert!(diag.reloads > 0);
    assert_eq!(diag.offload_fallbacks, 0);

    // Incremental refresh reuses unchanged offloaded handles.
    db.commit(
        1,
        Changes {
            records: vec![Record::new("ns-a", "new", "needle brandnew")],
            delete: Vec::new(),
        },
    )
    .expect("commit");
    let _reused = db
        .refresh(&mut spilled, |ns, _| ns == "ns-a")
        .expect("refresh");
    assert_eq!(
        spilled.search(&q).expect("after refresh").total,
        scan_res.total + 1
    );
    drop(spilled);
    assert_eq!(offload.used(), 0);
    assert_eq!(std::fs::read_dir(spill_dir.path()).expect("ls").count(), 0);

    // Tiny disk quota falls back cleanly to exact scan without error.
    let tiny = OffloadPool::new(OffloadOptions {
        dir: spill_dir.path().to_path_buf(),
        max_bytes: 1,
    })
    .expect("tiny pool");
    let fallback_view = db
        .resident(|ns, _| ns == "ns-a")
        .expect("base")
        .with_offload(tiny.clone())
        .configured(ResidentOptions::all(0))
        .expect("configure tiny");
    let mut fdiag = indicis::Diagnostics::default();
    let fres = fallback_view
        .search_with(&q, &Selection::default(), Some(&mut fdiag))
        .expect("search fallback");
    assert_eq!(fres.total, scan_res.total + 1);
    assert!(fdiag.offload_fallbacks > 0);
    assert_eq!(tiny.used(), 0);
}
