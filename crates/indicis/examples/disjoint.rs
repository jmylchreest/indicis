//! Compare opening independent layers with ordinary append, excluding construction.
use indicis::{Record, Segment, Segments};
use std::time::{Duration, Instant};

fn main() -> Result<(), indicis::Error> {
    for n in [16, 32, 64, 128] {
        let build = |block| {
            let rows = (0..1024)
                .map(|i| Record::new("writer", format!("{i:04}-{block:04}"), "cargo test"));
            Segment::build(rows, [])
        };
        let mut ordinary = Segments::default();
        let mut elapsed = Duration::ZERO;
        for block in 0..n {
            let layer = build(block)?;
            let start = Instant::now();
            ordinary.append(layer)?;
            elapsed += start.elapsed();
        }
        assert_eq!(ordinary.count()?, n * 1024);
        drop(ordinary);
        let layers = (0..n).map(build).collect::<Result<Vec<_>, _>>()?;
        let start = Instant::now();
        let bulk = Segments::from_disjoint(layers)?;
        let opened = start.elapsed();
        assert_eq!(bulk.count()?, n * 1024);
        println!("{n} layers: append {elapsed:?}, disjoint {opened:?}");
    }
    Ok(())
}
