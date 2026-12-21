use super::*;
use indicis::Results;
use std::time::Instant;

fn overlap(got: &Results, oracle: &Results) -> usize {
    got.hits
        .iter()
        .filter(|hit| {
            oracle
                .hits
                .iter()
                .any(|x| x.id == hit.id && x.namespace == hit.namespace)
        })
        .count()
}

fn rss() -> usize {
    std::fs::read_to_string("/proc/self/status")
        .expect("Linux RSS")
        .lines()
        .find(|line| line.starts_with("VmRSS:"))
        .and_then(|s| s.split_whitespace().nth(1))
        .expect("VmRSS")
        .parse()
        .expect("KiB")
}

pub fn run(n: usize, seed: u64) -> Result<(), Error> {
    let rows = records(n, seed);
    let start = Instant::now();
    let exact = resident(&rows)?;
    let resident_ms = start.elapsed().as_millis();
    let base = rss();
    let start = Instant::now();
    let graph = Graph::build(&rows, seed)?;
    let build_ms = start.elapsed().as_millis();
    let with_graph = rss();
    println!("build,{n},{seed},{resident_ms},{build_ms},{base},{with_graph}");
    let mut rng = Pcg64::seed_from_u64(seed ^ 0xabcdef);
    let points: Vec<_> = (0..24).map(|_| point(&mut rng)).collect();
    for (mode, filtered, hybrid) in [
        ("all", false, false),
        ("10pct", true, false),
        ("hybrid", false, true),
    ] {
        for k in [10, 100] {
            for ef in [128, 1024] {
                let mut hits = 0;
                let mut fallback = 0;
                let mut lexical_hits = 0;
                let mut times = [Vec::new(), Vec::new(), Vec::new()];
                for (i, x) in points.iter().enumerate() {
                    let mut q = query(x, k, filtered);
                    if hybrid {
                        q.text = format!("topic{i:03}");
                    }
                    let start = Instant::now();
                    let oracle = exact.search(&q)?;
                    times[0].push(start.elapsed().as_micros());
                    assert_eq!(oracle.hits.len(), k);
                    let start = Instant::now();
                    let (got, retried) = graph.search(&exact, &q, ef)?;
                    times[1].push(start.elapsed().as_micros());
                    assert_eq!(got.hits.len(), k);
                    fallback += usize::from(retried);
                    hits += overlap(&got, &oracle);
                    if hybrid {
                        let mut lexical = Request::literal(&q.text);
                        lexical.limit = k;
                        let start = Instant::now();
                        let text = exact.search(&lexical)?;
                        times[2].push(start.elapsed().as_micros());
                        lexical_hits += overlap(&text, &oracle);
                    } else {
                        times[2].push(0);
                    }
                }
                let [[a, b], [c, d], [e, f]] = times.map(|mut t| {
                    t.sort_unstable();
                    [t[11], t[22]]
                });
                println!(
                    "query,{n},{seed},{mode},{k},{ef},{hits},{fallback},{a},{b},{c},{d},{lexical_hits},{e},{f}"
                );
            }
        }
    }
    Ok(())
}
