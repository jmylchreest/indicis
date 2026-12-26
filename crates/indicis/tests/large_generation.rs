//! Run with `cargo test --release -p indicis --test large_generation -- --ignored`.
use indicis::{
    Changes, Database, FileStore, Key, Options, PageOptions, PagedReader, Record, Request, Weights,
};

#[test]
#[ignore = "writes and verifies four million durable rows"]
fn crosses_former_live_row_ceiling() {
    const N: usize = 4_000_000;
    let dir = tempfile::tempdir().expect("private directory");
    let open = || FileStore::open(dir.path()).expect("store");
    let mut db = Database::create(open(), Weights::default(), Options::default()).expect("new");
    let mut g = db
        .publish_directory(db.generation())
        .expect("paged directory");
    for base in (0..N).step_by(100_000) {
        let mut batch = Changes::default();
        batch
            .records
            .extend((base..base + 100_000).map(|i| Record::new("s", i.to_string(), "common")));
        g = db.commit(g, batch).expect("batch");
    }
    let mut last = Changes::default();
    last.records.push(Record::new("s", "last", "common needle"));
    g = db.commit(g, last).expect("cross former ceiling");
    drop(db);
    let mut db = Database::open(open(), Options::default()).expect("reopen");
    assert_eq!(db.verify().expect("verify"), N + 1);
    let q = Request::literal("common");
    let want = db.search(&q, |_, _| true).expect("direct");
    assert_eq!(want.total, N + 1);
    drop(db);
    let mut reader = PagedReader::open(
        FileStore::open_readonly(dir.path()).expect("reader"),
        PageOptions {
            cache: 8 << 20,
            workspace: 32 << 20,
            shared: None,
        },
    )
    .expect("paged");
    let got = reader
        .search_until(&q, |_, _| true, || false)
        .expect("broad");
    assert_eq!(got.total, N + 1);
    assert_eq!(
        serde_json::to_vec(&got.hits).expect("paged hits"),
        serde_json::to_vec(&want.hits).expect("direct hits")
    );
    let narrow = Request::literal("needle");
    assert_eq!(
        reader
            .search_until(&narrow, |_, _| true, || false)
            .expect("sparse")
            .total,
        1
    );

    let mut db = Database::open(open(), Options::default()).expect("reopen");
    let mut remove = Changes::default();
    remove.delete.push(Key {
        namespace: "s".into(),
        id: "last".into(),
    });
    let deleted = db.commit(g, remove).expect("delete");
    assert_eq!(db.search(&narrow, |_, _| true).expect("deleted").total, 0);
    assert_eq!(db.verify().expect("verify delete"), N);
    let count = |reader: &mut PagedReader<FileStore>| {
        reader
            .search_until(&narrow, |_, _| true, || false)
            .expect("query")
            .total
    };
    assert_eq!(count(&mut reader), 1);
    assert_eq!(reader.refresh().expect("refresh delete"), deleted);
    assert_eq!(count(&mut reader), 0);
    let restored = db.rollback(deleted, g).expect("restore large generation");
    let compacted = db.compact(restored).expect("compact large generation");
    assert_eq!(reader.refresh().expect("refresh compacted"), compacted);
    assert_eq!(count(&mut reader), 1);
    assert_eq!(db.verify().expect("verify compacted"), N + 1);
}
