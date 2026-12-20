//! Synthetic warm latency sample. Run with cargo run --release -p indicis --example history.
use indicis::{Index, Order, Record, Request, Segment, Segments};
use std::time::Instant;
fn main() {
    let count = if std::env::args().any(|s| s == "--million") {
        1_000_000
    } else {
        100_000
    };
    let cardinality = if std::env::args().any(|s| s == "--unique") {
        count
    } else {
        12345
    };
    let start = Instant::now();
    let mut db = Index::default();
    let mut packed = Segments::default();
    let compact = std::env::args().any(|s| s == "--packed");
    let input = (0..count).map(|n| {
        let mut record = Record::new(
            format!("host-{}", n % 8),
            n.to_string(),
            format!("kubectl logs service-{} --tail=100", n % cardinality),
        );
        record.time = n;
        record
    });
    if compact {
        packed
            .append(Segment::build(input, []).expect("segment"))
            .expect("append");
    } else {
        for record in input {
            db.upsert(record).expect("valid record");
        }
    }
    println!("{count} build {:?}", start.elapsed());
    #[cfg(target_os = "linux")]
    if let Ok(info) = std::fs::read_to_string("/proc/self/status") {
        for line in info
            .lines()
            .filter(|s| s.starts_with("VmHWM") || s.starts_with("VmRSS"))
        {
            println!("{line}");
        }
    }
    if compact && std::env::args().any(|s| s == "--reopen") {
        let mut bytes = Vec::new();
        let then = Instant::now();
        packed
            .single()
            .expect("base")
            .write_to(&mut bytes)
            .expect("encode");
        println!("snapshot {} bytes in {:?}", bytes.len(), then.elapsed());
        packed = Segments::default();
        let mut query = Request::literal("absent");
        query.order = Order::Recent;
        let mut cursor = std::io::Cursor::new(&bytes);
        let then = Instant::now();
        assert!(!Segment::might_match(&mut cursor, &query).expect("probe"));
        println!(
            "miss probe {} bytes in {:?}",
            cursor.position(),
            then.elapsed()
        );
        let then = Instant::now();
        packed
            .append(Segment::read_from(bytes.as_slice()).expect("reopen"))
            .expect("base");
        println!("reopen {:?}", then.elapsed());
    }
    for text in [
        "ctl logs",
        "service-1234 ",
        "absent",
        "logs logs logs-no",
        "ice-234 service-123",
    ] {
        let mut q = Request::literal(text);
        q.order = Order::Recent;
        q.distinct = true;
        let mut times = Vec::new();
        for _ in 0..101 {
            let then = Instant::now();
            std::hint::black_box(
                if compact {
                    packed.recent(&q, |_, _| true, || false)
                } else {
                    db.recent(&q, |_, _| true, || false)
                }
                .expect("query"),
            );
            times.push(then.elapsed());
        }
        times.sort_unstable();
        println!(
            "{text:?} p50 {:?} p95 {:?} p99 {:?}",
            times[50], times[95], times[99]
        );
    }
}
