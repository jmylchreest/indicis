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
