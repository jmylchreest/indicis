//! Synthetic measurement fixture. Never print inputs.
#![forbid(unsafe_code)]
use indicis::secrets::{Field, Input, Outcome, Provider};
use std::time::Instant;
fn main() {
    let start = Instant::now();
    #[cfg(feature = "kingfisher")]
    let detector = indicis_kingfisher::Detector::new().expect("scanner unavailable");
    #[cfg(not(feature = "kingfisher"))]
    let detector = indicis::secrets::Noop;
    let init = start.elapsed();
    // Construct the two synthetic HTTP examples in memory to keep the fixture credential-free.
    let samples = include_str!("../samples.txt")
        .replace(
            "@basic-user@",
            &format!("curl -u {}:{} https://example.invalid", "user", "example"),
        )
        .replace(
            "@basic-header@",
            &format!("curl -H 'Authorization: Basic {}'", "dXNlcjpwYXNz"),
        );
    let mut results = [0; 4];
    let start = Instant::now();
    for _ in 0..100 {
        for line in samples.lines() {
            let outcome = detector.scan(Input {
                field: Field::Command,
                bytes: std::hint::black_box(line.as_bytes()),
            });
            results[match outcome {
                Outcome::Clean => 0,
                Outcome::Detected(..) => 1,
                Outcome::Disabled => 2,
                _ => 3,
            }] += 1;
        }
    }
    println!(
        "init={init:?} scan={:?} [clean,detected,disabled,inconclusive]={results:?}",
        start.elapsed()
    );
}
