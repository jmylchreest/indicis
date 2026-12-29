//! An accelerator may discard information that exact ranking needs. See docs/index-only.md.
#![cfg(feature = "durable")]

use indicis::{
    Changes, CollectionReader, Database, Error, FieldPolicy, FileStore, Filter, Index, Key, Kind,
    OpenOptions, Options, Record, Request, Residency, Storage, Weights,
};
use std::{collections::BTreeMap, path::Path};

fn weights(project: bool) -> Weights {
    let field = FieldPolicy {
        kind: Kind::Text,
        analyser: None,
        filter: true,
        sort: false,
        aggregate: true,
        project,
        highlight: true,
        similarity: false,
    };
    Weights {
        fields: [("symbol".into(), 1.)].into(),
        policy: Some([("symbol".into(), field)].into()),
        ..Weights::default()
    }
}

fn row(id: &str, symbol: &str) -> Record {
    let mut record = Record::new("docs", id, "same primary text");
    record.fields.insert("symbol".into(), symbol.into());
    record
}

fn queries() -> [Request; 6] {
    let mut filter = Request::literal("abab");
    filter.filter = Filter::Eq("symbol".into(), "ababa".into());
    let mut groups = Request::literal("abab");
    groups.group = Some("symbol".into());
    let mut distinct = Request::literal("abab");
    distinct.distinct = true;
    let mut queries = [
        Request::literal("ababa"),
        Request::literal("abab"),
        Request::literal("ab"),
        filter,
        groups,
        distinct,
    ];
    for q in &mut queries {
        q.highlight = true;
    }
    queries
}

fn check(
    path: &Path,
    db: &mut Database<FileStore>,
    rows: &[Record],
    winner: &str,
    published: bool,
) -> Result<(), Error> {
    let mut oracle = Index::new(weights(true))?;
    for row in rows {
        oracle.upsert(row.clone())?;
    }
    assert_eq!(db.verify()?, rows.len());
    let (_, mut exported) = db.export()?;
    exported.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(
        serde_json::to_value(exported).expect("export"),
        serde_json::to_value(rows).expect("source")
    );

    let mut denied = Request::literal("ababa");
    denied.select.insert("symbol".into());
    assert!(
        oracle.search(&denied, |_, _| true)?.hits[0]
            .fields
            .contains_key("symbol")
    );
    let cases = queries();
    for residency in [Residency::Lazy, Residency::Budgeted, Residency::Full] {
        let mut reader = CollectionReader::open(
            FileStore::open_readonly(path)?,
            OpenOptions {
                residency,
                budget: 1 << 20,
                ..OpenOptions::default()
            },
            |_, _| true,
        )?;
        assert!(matches!(reader.search(&denied), Err(Error::Invalid)));
        for q in &cases {
            let want = oracle.search(q, |_, _| true)?;
            let (got, plan) = reader.search_with_diagnostics(q)?;
            if let Some(page) = plan.paged {
                if q.text == "ab" {
                    assert_eq!(page.fallback, Some("short_terms"));
                } else if q.text == "ababa" && published {
                    assert_eq!(page.candidates, rows.len());
                    assert!(page.used > 0);
                } else if q.text == "ababa" {
                    assert_eq!(page.fallback, Some("unpublished"));
                }
            }
            assert_eq!(got.generation, db.generation());
            assert_eq!(got.hits[0].id, winner);
            if q.text == "ababa" {
                assert_eq!(got.total, 1);
            }
            if q.text == "abab"
                && matches!(q.filter, Filter::AnyRecord)
                && !q.distinct
                && rows.len() == 2
            {
                assert_eq!(got.hits.len(), 2);
                let prefix = &got.hits[0];
                let interior = &got.hits[1];
                assert_eq!(prefix.score.to_bits(), 2_f64.to_bits());
                assert_eq!(interior.score.to_bits(), 1_f64.to_bits());
                assert_eq!((prefix.spans[0].start, prefix.spans[0].end), (0, 4));
                assert_eq!((interior.spans[0].start, interior.spans[0].end), (1, 5));
            }
            assert_eq!(
                (got.total, got.unique, got.groups),
                (want.total, want.unique, want.groups)
            );
            assert_eq!(
                serde_json::to_value(got.hits).expect("reader"),
                serde_json::to_value(want.hits).expect("scan")
            );
        }
    }
    Ok(())
}

fn postings(path: &Path, db: &mut Database<FileStore>) -> Result<BTreeMap<String, Vec<u8>>, Error> {
    db.publish_weighted_pages(db.generation(), 2)?;
    db.collect(db.generation(), 1, true)?;
    let store = FileStore::open_readonly(path)?;
    let mut objects = BTreeMap::new();
    for name in store.list()? {
        if name.starts_with("post-") || name.starts_with("plist-") {
            let bytes = store.get(&name)?.to_vec();
            objects.insert(name, bytes);
        }
    }
    assert!(objects.values().any(|bytes| bytes.starts_with(b"IMFP\x03")));
    assert!(objects.keys().any(|key| key.starts_with("plist-")));
    // One shared root, directory and data page for the two identical buckets.
    assert_eq!(objects.values().map(Vec::len).sum::<usize>(), 45 + 42 + 10);
    Ok(objects)
}

#[test]
fn identical_weighted_postings_have_different_hits_scores_and_spans() -> Result<(), Error> {
    let tmp = tempfile::tempdir().expect("directory");
    let path = tmp.path();
    let before = [row("a", "ababa"), row("b", "babab")];
    let after = [row("a", "babab"), row("b", "ababa")];
    let mut db = Database::import(
        FileStore::open(path)?,
        weights(false),
        Options {
            compression: 0,
            ..Options::default()
        },
        before.to_vec(),
    )?;
    let first = postings(path, &mut db)?;
    check(path, &mut db, &before, "a", true)?;
    drop(db);

    let mut db = Database::open(FileStore::open(path)?, Options::default())?;
    db.commit(
        db.generation(),
        Changes {
            records: after.to_vec(),
            ..Changes::default()
        },
    )?;
    check(path, &mut db, &after, "b", false)?;
    // Each row still supplies exactly the trigrams 'aba' and 'bab'.
    assert_eq!(first, postings(path, &mut db)?);
    check(path, &mut db, &after, "b", true)?;
    db.compact(db.generation())?;
    check(path, &mut db, &after, "b", false)?;
    db.commit(
        db.generation(),
        Changes {
            records: vec![],
            delete: vec![Key {
                namespace: "docs".into(),
                id: "a".into(),
            }],
        },
    )?;
    db.publish_weighted_pages(db.generation(), 1)?;
    check(path, &mut db, &after[1..], "b", true)?;
    Ok(())
}
