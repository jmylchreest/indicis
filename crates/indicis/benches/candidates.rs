//! Time complete candidate streams on already-open synthetic histories.
use indicis::{
    CandidateQuery::{self, Prefix, Subsequence},
    Record, Segment, Segments,
};
use std::hint::black_box;

fn main() {
    divan::main();
}

#[divan::bench(
    consts = [100_000, 1_000_000],
    args = [Prefix("git "), Prefix("git status project-00000"), Subsequence("gst"), Subsequence("g"), Subsequence("xyz")],
    sample_count = 21,
    sample_size = 1
)]
fn stream<const ROWS: usize>(bencher: divan::Bencher, query: CandidateQuery<'static>) {
    let unique = if ROWS == 100_000 { ROWS } else { 10_000 };
    let records = (0..ROWS).map(|i| {
        let n = i % unique;
        let command = if n % 10 == 0 {
            "git status"
        } else {
            "cargo build"
        };
        Record::new("shell", i.to_string(), format!("{command} project-{n:05}"))
    });
    let segment = Segment::build(records, []).expect("synthetic records");
    let view = Segments::from_disjoint([segment]).expect("unique executions");
    let expected = match query {
        Prefix("git ") | Subsequence("gst") => ROWS / 10,
        Prefix(_) => ROWS / unique,
        Subsequence("g") => ROWS,
        Subsequence(_) => 0,
    };
    bencher.bench_local(|| {
        let mut count = 0;
        for key in view.candidates(black_box(query), |_, _| true, || false) {
            black_box(key.expect("current generation"));
            count += 1;
        }
        assert_eq!(count, expected);
    });
}
