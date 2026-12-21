//! Static publication and lazy reads on the same pages as the Go suite.
use indicis::{Document, PublicationOptions, Reader, write_colophon_with_passages};
use std::{collections::BTreeMap, hint::black_box, io};

fn main() {
    divan::main();
}

fn pages() -> Vec<Document> {
    (0..100)
        .map(|i| {
            let id = format!("page{i:04}");
            Document {
                url: format!("/{id}"),
                title: format!("Deploy {id}"),
                body: format!(
                    "{} rollback {id}",
                    "Public release notes for café 東京 monitoring. ".repeat(40)
                ),
                id,
                meta: BTreeMap::from([("type".into(), "documentation".into())]),
            }
        })
        .collect()
}

fn publish(docs: &[Document], fuzzy: bool) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    write_colophon_with_passages(
        docs,
        PublicationOptions {
            fuzzy,
            ..PublicationOptions::default()
        },
        |key, data| {
            files.insert(key.to_owned(), data.to_vec());
            Ok(())
        },
    )
    .expect("publish pages");
    assert!(files.contains_key("manifest.json"));
    files
}

#[divan::bench(args = [false, true], sample_count = 10, sample_size = 1)]
fn publication(bencher: divan::Bencher, fuzzy: bool) {
    let docs = pages();
    bencher.bench_local(|| publish(black_box(&docs), fuzzy));
}

#[divan::bench(args = [false, true], sample_count = 10)]
fn lazy_read(bencher: divan::Bencher, reopen: bool) {
    let files = publish(&pages(), true);
    let open = || {
        Reader::open(|key| {
            files
                .get(key)
                .map(Vec::as_slice)
                .ok_or_else(|| io::ErrorKind::NotFound.into())
        })
        .expect("open pages")
    };
    let mut reader = open();
    let query = |reader: &mut Reader<_>| {
        let hits = reader
            .search(black_box("roll"), 5, true)
            .expect("read pages");
        assert_eq!(hits.len(), 5);
        assert_eq!(hits[0].id, "page0000");
    };
    query(&mut reader);
    bencher.bench_local(|| {
        if reopen {
            reader = open();
        }
        query(&mut reader);
    });
}
