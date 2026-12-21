//! Same synthetic data, requests and weights as `go/resident_bench_test.go`.
use indicis::{
    Batch, Diagnostics, Engine, Order, Record, Request, Resident, ResidentOptions, Selection,
    Weights,
};
use serde_json::{json, to_value};
use std::{hint::black_box, time::Instant};

#[global_allocator]
static ALLOC: divan::AllocProfiler = divan::AllocProfiler::system();

const PROFILES: [&str; 4] = ["name", "recent", "weighted", "analysed"];
const QUERIES: [&str; 3] = ["GetHTTPClient01234", "NoSuchSymbol", "Client"];
const MODES: [&str; 3] = ["scan", "auto", "diagnostics"];

fn collection(profile: &str) -> Resident {
    let records = (0..5164)
        .map(|i| {
            let name = format!("GetHTTPClient{i:05}");
            let mut row = Record::new("symbols", i.to_string(), &name);
            row.fields
                .insert("signature".into(), format!("func {name}(ctx Context)"));
            row.fields.insert(
                "doc".into(),
                format!(
                    "Look up service{:03} and return its configuration.",
                    i % 101
                ),
            );
            row.fields.insert("language".into(), "go".into());
            row
        })
        .collect();
    let weights = if matches!(profile, "weighted" | "analysed") {
        let mut rule = json!({"kind":"text","highlight":true});
        if profile == "analysed" {
            rule["analyzer"] = json!("identifier-1");
        }
        serde_json::from_value(json!({"fields":{"text":4,"signature":2,"doc":1},"policy":{
            "text":rule,"signature":rule,"doc":rule,"language":{"kind":"keyword","filter":true,"aggregate":true}
        }})).expect("weights")
    } else {
        Weights::default()
    };
    Resident::from_batch(Batch {
        version: 1,
        records,
        weights,
        queries: vec![],
    })
    .expect("rows")
}

fn prepare(profile: &str) -> Resident {
    collection(profile)
        .configured(ResidentOptions {
            trigram_fields: Vec::new(),
            engines: vec![Engine::Trigram],
            prepare: profile == "analysed",
            budget: 64 << 20,
        })
        .expect("configure")
}

fn request(profile: &str, text: &str) -> Request {
    let mut q = Request::literal(text);
    q.limit = 20;
    if profile == "recent" {
        q.order = Order::Recent;
    }
    q
}

fn run<'a>(view: &'a Resident, q: &'a Request, mode: &str) -> impl FnMut() + use<'a> {
    let scan = Selection {
        engines: vec![Engine::Scan],
        ..Selection::default()
    };
    let auto = Selection::default();
    let oracle = view.search_with(q, &scan, None).expect("scan");
    let mut stats = Diagnostics::default();
    let actual = view.search_with(q, &auto, Some(&mut stats)).expect("auto");
    assert_eq!(
        to_value(oracle).expect("json"),
        to_value(actual).expect("json")
    );
    let selection = if mode == "scan" { scan } else { auto };
    let instrument = mode == "diagnostics";
    move || {
        black_box(
            view.search_with(q, &selection, instrument.then_some(&mut stats))
                .expect("search"),
        );
    }
}

#[divan::bench(args = PROFILES, sample_count = 21, sample_size = 1)]
fn selective(bencher: divan::Bencher, profile: &str) {
    let view = prepare(profile);
    let q = request(profile, QUERIES[0]);
    bencher.bench_local(run(&view, &q, "auto"));
}

#[divan::bench(args = QUERIES, sample_count = 21, sample_size = 1)]
fn weighted_scan(bencher: divan::Bencher, text: &str) {
    let view = prepare("weighted");
    let q = request("weighted", text);
    bencher.bench_local(run(&view, &q, "scan"));
}

#[divan::bench(args = QUERIES, sample_count = 21, sample_size = 1)]
fn weighted_indexed(bencher: divan::Bencher, text: &str) {
    let view = prepare("weighted");
    let q = request("weighted", text);
    bencher.bench_local(run(&view, &q, "auto"));
}

fn main() {
    if std::env::var_os("INDICIS_RESIDENT_REPORT").is_none() {
        divan::main();
        return;
    }
    for profile in PROFILES {
        let view = prepare(profile);
        for text in QUERIES {
            let q = request(profile, text);
            let mut stats = Diagnostics::default();
            view.search_with(&q, &Selection::default(), Some(&mut stats))
                .expect("search");
            for mode in MODES {
                let mut work = run(&view, &q, mode);
                let mut samples = [0; 51];
                for sample in &mut samples {
                    let start = Instant::now();
                    work();
                    *sample = start.elapsed().as_nanos();
                }
                samples.sort_unstable();
                println!(
                    "{profile} {text} {mode} {} {} {} {}",
                    samples[25],
                    samples[48],
                    if mode == "scan" {
                        5164
                    } else {
                        stats.rows_visited
                    },
                    stats.index_bytes
                );
            }
        }
    }
}
