//! Selective field search, including a complete results comparison.
use indicis::{
    CollectionReader, FileStore, Filter, OpenOptions, Record, Request, Residency, SecondaryFields,
    Weights, build_secondary, import_stream_with_leaf_rows,
};
use std::time::Instant;
fn data() -> impl Iterator<Item = Result<Record, indicis::Error>> {
    (0..32768).map(|i| {
        let name = if i % 2048 == 0 {
            "needle".to_owned()
        } else {
            format!("item{i}")
        };
        let mut record = Record::new("symbols", i.to_string(), format!("symbol {name}"));
        if std::env::var_os("INDICIS_PAYLOAD").is_some() {
            record
                .fields
                .insert("payload".into(), format!("{i:08}").repeat(128));
        }
        record.fields.insert("name".into(), name);
        record.numbers.insert("line".into(), i);
        Ok(record)
    })
}

fn main() -> Result<(), indicis::Error> {
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("scratch");
    configure(dir.path())?;
    let start = Instant::now();
    let rows = setting("INDICIS_LEAF_ROWS", 512);
    import_stream_with_leaf_rows(
        dir.path(),
        Weights::default(),
        data(),
        tmp.path(),
        rows,
        || false,
    )?;
    println!("import {:?}", start.elapsed());
    let file = tmp.path().join("name");
    let fields = SecondaryFields {
        keyword: "name".into(),
        numeric: String::new(),
    };
    let start = Instant::now();
    let digest = build_secondary(dir.path(), &file, 1, &fields, || false)?;
    println!(
        "index {:?} {} bytes",
        start.elapsed(),
        file.metadata().expect("metadata").len()
    );
    read_probe(dir.path(), &file, &fields, &digest)?;
    update_probe(dir.path(), tmp.path(), &file, &fields, &digest)
}

fn read_probe(
    path: &std::path::Path,
    file: &std::path::Path,
    fields: &SecondaryFields,
    digest: &str,
) -> Result<(), indicis::Error> {
    for mode in [Residency::Lazy, Residency::Budgeted] {
        let mut reader = CollectionReader::open(
            FileStore::open_readonly(path)?,
            OpenOptions {
                residency: mode,
                budget: setting("INDICIS_BUDGET", 8 << 20),
                ..OpenOptions::default()
            },
            |_, id| id != "0",
        )?;
        let mut q = Request::literal("symbol");
        q.filter = Filter::Eq("name".into(), "needle".into());
        let expected = reader.search(&q)?;
        assert_eq!(expected.total, 15);
        for indexed in [false, true] {
            if indexed {
                let attach = Instant::now();
                reader.attach_secondary(file, fields.clone(), digest, || false)?;
                println!("{mode:?} attach {:?}", attach.elapsed());
            }
            reader.trim();
            let mut times = Vec::new();
            let mut blocks = 0;
            let mut decoded = 0;
            let (mut hits, mut misses) = (0, 0);
            for _ in 0..9 {
                let t = Instant::now();
                let (result, diag) = reader.search_with_diagnostics(&q)?;
                times.push(t.elapsed());
                let stats = diag.paged.expect("paged");
                assert_eq!(stats.secondary, indexed);
                blocks = stats.blocks_visited;
                decoded = stats.decoded;
                (hits, misses) = (stats.hits, stats.misses);
                assert_eq!(
                    serde_json::to_value(&result).expect("actual"),
                    serde_json::to_value(&expected).expect("oracle")
                );
            }
            let first = times[0];
            times.sort_unstable();
            println!(
                "{mode:?} indexed {indexed} first {first:?} median {:?} max {:?} blocks {blocks} decoded {decoded} hits {hits} misses {misses}",
                times[4], times[8]
            );
        }
    }
    Ok(())
}

fn retained(path: &std::path::Path) -> u64 {
    std::fs::read_dir(path)
        .expect("list")
        .map(|entry| entry.expect("file").metadata().expect("size"))
        .filter(std::fs::Metadata::is_file)
        .map(|m| m.len())
        .sum()
}

fn update_probe(
    path: &std::path::Path,
    tmp: &std::path::Path,
    file: &std::path::Path,
    fields: &SecondaryFields,
    digest: &str,
) -> Result<(), indicis::Error> {
    let dest = tmp.join("next");
    let mut r = Record::new("symbols", "2048", "changed");
    r.fields.insert("name".into(), "replacement".into());
    let changes = indicis::Changes {
        records: vec![r],
        delete: vec![indicis::Key {
            namespace: "symbols".into(),
            id: "4096".into(),
        }],
    };
    let logical = serde_json::to_vec(&changes).expect("encode").len();
    let before = retained(path);
    let t = Instant::now();
    let (_, digests) = indicis::commit_indexed(
        path,
        1,
        changes,
        &[indicis::IndexOutput {
            destination: &dest,
            fields,
            previous: Some((file, digest)),
        }],
        || false,
    )?;
    let update = t.elapsed();
    let t = Instant::now();
    let full = build_secondary(path, &tmp.join("rebuilt"), 2, fields, || false)?;
    assert_eq!(full, digests[0]);
    println!(
        "commit with reuse {update:?} full rebuild alone {:?}",
        t.elapsed()
    );
    let growth = retained(path) - before;
    let sidecar = dest.metadata().expect("index").len();
    println!("base {before} growth {growth} new_index {sidecar} logical {logical}");
    let mut reader = CollectionReader::open(
        FileStore::open_readonly(path)?,
        OpenOptions::default(),
        |_, id| id != "0",
    )?;
    let mut q = Request::literal("symbol");
    q.filter = Filter::Eq("name".into(), "needle".into());
    let expected = reader.search(&q)?;
    assert_eq!(expected.total, 13);
    reader.attach_secondary(&dest, fields.clone(), &full, || false)?;
    let (got, diag) = reader.search_with_diagnostics(&q)?;
    assert!(diag.paged.expect("paged").secondary);
    assert_eq!(
        serde_json::to_value(got).expect("got"),
        serde_json::to_value(expected).expect("expected")
    );
    Ok(())
}

fn configure(path: &std::path::Path) -> Result<(), indicis::Error> {
    if let Ok(value) = std::env::var("INDICIS_PAGE_BYTES") {
        indicis::configure_pages(
            path,
            &indicis::PageLayout {
                bytes: value.parse().expect("page size"),
                cluster: std::env::var("INDICIS_CLUSTER").unwrap_or_default(),
                number: "line".into(),
            },
        )?;
    }
    Ok(())
}

fn setting(name: &str, default: usize) -> usize {
    std::env::var(name).map_or(default, |s| s.parse().expect("numeric setting"))
}
