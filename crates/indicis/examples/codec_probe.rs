//! Linux timing probe for benches/codecs.py. Only use synthetic compressed blocks.
use indicis::Error;
use std::{env, fs, hint::black_box, time::Instant};
use zeroize::Zeroizing;

const LIMIT: u64 = 64 << 20;
#[path = "../src/engine/durable/codec.rs"]
// The production module also provides configuration and uses parent visibility.
#[allow(dead_code, clippy::redundant_pub_crate)]
mod codec;

fn cpu_ns() -> Result<u64, Box<dyn std::error::Error>> {
    Ok(fs::read_to_string("/proc/thread-self/schedstat")?
        .split_whitespace()
        .next()
        .ok_or("missing runtime")?
        .parse()?)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let op = args.next().ok_or("operation")?;
    let level = args.next().ok_or("codec")?.parse()?;
    let rounds = args.next().ok_or("rounds")?.parse::<usize>()?;
    let mut pages = Vec::new();
    for path in args {
        let raw = codec::decode(&fs::read(path)?).map_err(|_| "source codec")?;
        let encoded = codec::encode(raw.clone(), level).map_err(|_| "encode")?;
        let decoded = codec::decode(&encoded).map_err(|_| "decode")?;
        if raw != decoded {
            return Err("round trip".into());
        }
        pages.push((raw, encoded));
    }
    let size: usize = pages.iter().map(|(r, _)| r.len()).sum();
    if size == 0 || size.saturating_mul(rounds) > 128 << 20 {
        return Err("invalid data size".into());
    }
    // Preallocate the owned inputs required by encode, including in control runs.
    let inputs: Vec<_> = if op.starts_with("encode") {
        (0..rounds)
            .flat_map(|_| pages.iter().map(|(r, _)| r.clone()))
            .collect()
    } else {
        Vec::new()
    };
    let cpu = cpu_ns()?;
    let start = Instant::now();
    match op.as_str() {
        "encode" => {
            for input in inputs {
                drop(black_box(
                    codec::encode(input, level).map_err(|_| "encode")?,
                ));
            }
        }
        "decode" => {
            for _ in 0..rounds {
                for (_, data) in &pages {
                    drop(black_box(codec::decode(data).map_err(|_| "decode")?));
                }
            }
        }
        "encode-control" | "decode-control" => {}
        _ => return Err("operation".into()),
    }
    let elapsed = start.elapsed().as_nanos();
    let runtime = cpu_ns()? - cpu;
    println!("{size} {elapsed} {runtime}");
    Ok(())
}
