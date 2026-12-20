//! Synthetic warm latency sample. Run with cargo run --release -p indicis --example history.
use indicis::{Index, Order, Record, Request};
use std::time::Instant;
fn main() {
    let count = if std::env::args().nth(1).as_deref() == Some("--million") {
        1_000_000
    } else {
        100_000
    };
    let start = Instant::now();
    let mut db = Index::default();
    for n in 0..count {
        let mut record = Record::new(
            format!("host-{}", n % 8),
            n.to_string(),
            format!("kubectl logs service-{} --tail=100", n % 12345),
        );
        record.time = n;
        db.upsert(record).expect("valid record");
    }
    println!("{count} build {:?}", start.elapsed());
    for text in ["ctl logs", "service-1234 ", "absent"] {
        let mut q = Request::literal(text);
        q.order = Order::Recent;
        q.distinct = true;
        let mut times = Vec::new();
        for _ in 0..101 {
            let then = Instant::now();
            std::hint::black_box(db.recent(&q, |_, _| true, || false).expect("query"));
            times.push(then.elapsed());
        }
        times.sort_unstable();
        println!(
            "{text:?} p50 {:?} p95 {:?} p99 {:?}",
            times[50], times[95], times[99]
        );
    }
}
