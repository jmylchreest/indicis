//! End-to-end qualification for streamed fields, BM25F and fusion.
//! See `benches/streamed_static/README.md` for measurement definitions.
use indicis::{
    Analyser, CompactOptions, Document, Error, PublicationOptions, Reader, StaticCollection,
    StaticSettings,
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn collection(custom: &BTreeMap<String, String>) -> StaticCollection {
    let fields = |weight: u32| {
        json!({"type":"fields-v1", "fields":[
            {"name":"title","source":"title","weight":weight},
            {"name":"heading","source":"custom","text":custom,"weight":2},
            {"name":"body","source":"body","weight":1}
        ]})
    };
    serde_json::from_value(json!({
        "engines":{"boost":fields(5),"combined":fields(3),"plain":{"type":"bm25-v1"}},
        "plans":{
            "default":{"engines":["boost","combined"],"fusion":"rrf-v1"},
            "weighted":{"engines":["combined","plain"],"fusion":"sum-v1","weights":[1,0.25]}
        }
    }))
    .expect("configuration")
}

fn row(n: u32) -> (Document, String) {
    let id = format!("page{n:08}");
    let paragraph = "Deployment guide covering rollback alerts metrics storage and migration. ";
    let document = Document {
        url: format!("/{id}"),
        title: format!("Release {id}"),
        id,
        body: format!("{}topic{n:08}", paragraph.repeat(96)),
        meta: BTreeMap::new(),
    };
    (document, format!("Chapter section{n:08}"))
}

fn peak_rss() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
    Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? * 1024)
}

// tempfile_in creates anonymous files. A directory walk misses all spills.
fn scratch_bytes(scratch: &Path) -> Option<u64> {
    Some(
        fs::read_dir("/proc/self/fd")
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                if !fs::read_link(&path).ok()?.starts_with(scratch) {
                    return None;
                }
                Some(fs::metadata(path).ok()?.len())
            })
            .sum(),
    )
}

fn cold(root: &Path, count: u32, query: &str, plan: &str) -> Value {
    let requests = Cell::new(0_u64);
    let bytes = Cell::new(0_u64);
    let start = Instant::now();
    let reader = Reader::open(|name| {
        let file = fs::File::open(root.join(name))?;
        requests.set(requests.get() + 1);
        bytes.set(bytes.get() + file.metadata()?.len());
        Ok(file)
    })
    .expect("open");
    assert_eq!(reader.document_count(), count);
    let hits = reader
        .search_plan(query, 5, false, plan)
        .expect("cold query");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, format!("page{:08}", count - 1));
    json!({
        "plan":plan, "query":query, "open_query_us":start.elapsed().as_micros(),
        "requests":requests.get(), "object_bytes":bytes.get()
    })
}

fn check_limit(count: u32, bm25f: &BTreeSet<String>) {
    let mut custom = BTreeMap::new();
    let docs: Vec<_> = (0..count)
        .map(|i| {
            let (doc, heading) = row(i);
            custom.insert(doc.id.clone(), heading);
            doc
        })
        .collect();
    assert_eq!(
        CompactOptions::default().publish_with_bm25f(
            &docs,
            PublicationOptions::default(),
            Analyser::Simple,
            &StaticSettings::default(),
            &collection(&custom),
            bm25f,
            |_, _| panic!("over-budget source emitted output")
        ),
        Err(Error::Limit)
    );
}

fn main() {
    let count = std::env::var("INDICIS_STREAM_DOCS").map_or(12_000, |s| {
        s.parse::<u32>().expect("numeric document count")
    });
    assert!((1..=100_000_000).contains(&count));
    let (sample, _) = row(0);
    let source_bytes =
        (sample.title.len() + sample.body.len() + sample.url.len() + sample.id.len() + 128) as u64
            * u64::from(count);
    let body_tokens = Analyser::Simple.tokens(&sample.body).len() as u64 * u64::from(count);
    let bm25f = BTreeSet::from(["combined".to_owned()]);
    let options = CompactOptions::default();
    let settings = StaticSettings::default();
    if std::env::var_os("INDICIS_STREAM_VERIFY_LIMIT").is_some() {
        assert!(source_bytes > 64 << 20);
        check_limit(count, &bm25f);
        println!(
            "{}",
            json!({"v3":"Limit","documents":count,"source_charge":source_bytes,"body_tokens":body_tokens})
        );
        return;
    }
    let output = tempfile::tempdir().expect("staging");
    let root = output.path();
    for dir in ["index", "fragment", "scratch"] {
        fs::create_dir(root.join(dir)).expect("mkdir");
    }
    let scratch = root.join("scratch").canonicalize().expect("scratch");
    let mut emitted = 0_u64;
    let mut stored = 0_u64;
    let mut objects = 0_u64;
    let rows = (0..count).rev().map(|i| {
        let (doc, heading) = row(i);
        Ok((doc, BTreeMap::from([("heading".into(), heading)])))
    });
    let start = Instant::now();
    let peak = thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<()>();
        let dir = &scratch;
        let sampler = scope.spawn(move || {
            let mut high = None;
            while rx.recv_timeout(Duration::from_millis(2)) == Err(mpsc::RecvTimeoutError::Timeout)
            {
                high = high.max(scratch_bytes(dir));
            }
            high
        });
        options
            .publish_paged_with_bm25f(
                rows,
                PublicationOptions::default(),
                Analyser::Simple,
                &settings,
                &collection(&BTreeMap::new()),
                &scratch,
                &bm25f,
                |name, data| {
                    let path = root.join(name);
                    let bytes = data.len() as u64;
                    emitted += bytes;
                    if !path.exists() {
                        stored += bytes;
                        objects += 1;
                    }
                    fs::write(path, data).map_err(|_| Error::Unavailable)
                },
            )
            .expect("streamed publication");
        drop(tx);
        sampler.join().expect("scratch sampler")
    });
    let elapsed = start.elapsed();
    let rss = peak_rss();
    let last = count - 1;
    println!(
        "{}",
        json!({
            "v":5,"documents":count,"source_charge":source_bytes,"body_tokens":body_tokens,
            "publish_ms":elapsed.as_millis(),"peak_rss_bytes":rss,"sampled_scratch_bytes":peak,
            "emitted_bytes":emitted,"stored_bytes":stored,"objects":objects,
            "cold":[
                cold(root,count,&format!("section{last:08}"),"default"),
                cold(root,count,&format!("topic{last:08}"),"weighted")
            ]
        })
    );
}
