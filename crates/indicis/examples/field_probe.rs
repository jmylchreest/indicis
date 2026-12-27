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
    import_stream_with_leaf_rows(
        dir.path(),
        Weights::default(),
        data(),
        tmp.path(),
        512,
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
    for mode in [Residency::Lazy, Residency::Budgeted] {
        let mut reader = CollectionReader::open(
            FileStore::open_readonly(dir.path())?,
            OpenOptions {
                residency: mode,
                budget: 8 << 20,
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
                reader.attach_secondary(&file, fields.clone(), &digest, || false)?;
            }
            let mut times = Vec::new();
            let mut blocks = 0;
            let mut decoded = 0;
            for _ in 0..9 {
                let t = Instant::now();
                let (result, diag) = reader.search_with_diagnostics(&q)?;
                times.push(t.elapsed());
                let stats = diag.paged.expect("paged");
                assert_eq!(stats.secondary, indexed);
                blocks = stats.blocks_visited;
                decoded = stats.decoded;
                assert_eq!(
                    serde_json::to_value(&result).expect("actual"),
                    serde_json::to_value(&expected).expect("oracle")
                );
            }
            times.sort_unstable();
            println!(
                "{mode:?} indexed {indexed} median {:?} blocks {blocks} decoded {decoded}",
                times[4]
            );
        }
    }
    let dest = tmp.path().join("next");
    let mut r = Record::new("symbols", "0", "changed");
    r.fields.insert("name".into(), "replacement".into());
    let t = Instant::now();
    let (_, digests) = indicis::commit_indexed(
        dir.path(),
        1,
        indicis::Changes {
            records: vec![r],
            delete: vec![],
        },
        &[indicis::IndexOutput {
            destination: &dest,
            fields: &fields,
            previous: Some((&file, &digest)),
        }],
        || false,
    )?;
    let update = t.elapsed();
    let t = Instant::now();
    let full = build_secondary(dir.path(), &tmp.path().join("rebuilt"), 2, &fields, || {
        false
    })?;
    assert_eq!(full, digests[0]);
    println!(
        "commit with reuse {update:?} full rebuild alone {:?}",
        t.elapsed()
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
