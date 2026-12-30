//! Mixed literal and token fields must preserve exhaustive ranking on paged reads.
#![cfg(feature = "durable")]

use indicis::{
    Changes, CollectionReader, Database, Error, FileStore, Filter, Index, Key, OpenOptions,
    Options, PartitionRequest, Record, Request, Residency, Weights, commit_ranges,
    configure_compact_columns, describe_snapshot, search_partitions,
};
use std::path::Path;

fn row(id: &str, text: &str, tokens: &str) -> Record {
    let mut r = Record::new("code", id, text);
    r.fields.insert("name".into(), tokens.into());
    r
}

fn fixture(path: &Path, analyser: &str) -> Result<(Index, CollectionReader<FileStore>), Error> {
    let schema: Weights = serde_json::from_value(serde_json::json!({
        "fields": {"text":4,"name":1},
        "policy": {
            "text":{"kind":"text","filter":true},
            "name":{"kind":"text","analyzer":analyser}
        }
    }))
    .expect("schema");
    let mut rows = vec![
        row("first", "quartz route", "quartz route"),
        row("second", "quartz route", "quartz route"),
        row("denied", "quartz route", "quartz route"),
        row("typo", "quarts route", "quarts route"),
        row("partial", "quartz", "quartz"),
        row("wrong-field", "other", "quartz route"),
        row("both", "schedule", "schedule"),
        row("literal", "reschedule", "other"),
        row("analysed", "other", "schedule kernel worker"),
        row("punctuation", "schedule_work", "schedule_work"),
        row("identifier", "GetHTTPClient", "GetHTTPClient"),
        row("infix", "other", "reschedule"),
        row("prefix", "scheduler", "scheduler"),
        // Dotted I and the Kelvin sign fold to ASCII only in the analysed field.
        row("unicode", "other", "İstanbul \u{212a}ernel"),
        row("accent", "CAFÉ", "CAFÉ"),
        row("expanding", "other", "Straße Cafe\u{301}"),
        row("split", "other", "SCHEDULE other WORK"),
        row("update", "schedule", "schedule"),
        row("delete", "schedule", "schedule"),
    ];
    rows.extend((0..320).map(|i| row(&i.to_string(), "unrelated", "unrelated")));
    let mut scan = Index::new(schema.clone())?;
    for record in &rows {
        scan.upsert(record.clone())?;
    }
    configure_compact_columns(path, true)?;
    Database::import(FileStore::open(path)?, schema, Options::default(), rows)?;
    let generation = commit_ranges(path, 1, Changes::default(), || false)?;
    let contract = describe_snapshot(path, generation, "code", None, || false)?;
    assert_eq!(contract.manifest, 4);
    assert!(contract.required.iter().any(|format| format == "irb7"));
    let reader = CollectionReader::open(
        FileStore::open_readonly(path)?,
        OpenOptions {
            residency: Residency::Budgeted,
            budget: 4 << 20,
            ..OpenOptions::default()
        },
        |_, _| true,
    )?;
    Ok((scan, reader))
}

fn publish(path: &Path, reader: &mut CollectionReader<FileStore>) -> Result<(), Error> {
    let mut db = Database::open(FileStore::open(path)?, Options::default())?;
    let generation = db.publish_postings_checked(reader.generation())?;
    assert_eq!(reader.refresh()?, generation);
    Ok(())
}

#[test]
fn selective_mixed_identifier_prunes_rows() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("store");
    let (_, mut reader) = fixture(dir.path(), "simple-1")?;
    let q = Request::literal("schedule");
    let (_, before) = reader.search_with_diagnostics(&q)?;
    let scan = before.paged.expect("paged scan");
    assert_eq!(scan.published, 0);
    publish(dir.path(), &mut reader)?;
    let (hits, after) = reader.search_with_diagnostics(&q)?;
    for id in ["literal", "analysed", "both"] {
        assert!(hits.hits.iter().any(|hit| hit.id == id), "{id}");
    }
    let indexed = after.paged.expect("paged postings");
    assert!(indexed.published > 0 && indexed.used > 0, "{indexed:?}");
    assert!(
        indexed.rows_examined < scan.rows_examined,
        "{indexed:?} vs {scan:?}"
    );
    Ok(())
}

fn check_pages(
    path: &Path,
    reader: &mut CollectionReader<FileStore>,
    scan: &Index,
) -> Result<(), Error> {
    let store = FileStore::open_readonly(path)?;
    let mut typo = Request::literal("GetHTTPClienx");
    typo.fuzzy = true;
    let mut two_edits = Request::literal("XetYTTPClient");
    two_edits.fuzzy = true;
    let mut filtered = Request::literal("schedule");
    filtered.filter = Filter::Eq("text".into(), "schedule".into());
    let mut required = Request::parse(r#""schedule" | "other""#)?;
    required.filter = Filter::Contains("text".into(), "schedule".into());
    for mut q in [
        Request::literal("schedule"),
        Request::literal("GetHTTPClient"),
        Request::literal("GetQuartzRoute"),
        Request::parse("^schedule$")?,
        Request::literal("other kernel"),
        Request::literal("chedu"),
        Request::literal("schedule_work"),
        Request::literal("schedule.work"),
        Request::literal("istanbul"),
        Request::literal("kernel"),
        Request::literal("café"),
        typo,
        two_edits,
        filtered,
        required,
    ] {
        let expected = scan.search(&q, |_, _| true)?;
        assert_eq!(
            expected.total == 0,
            q.text == "GetQuartzRoute",
            "{}",
            q.text
        );
        assert_eq!(expected.total, expected.hits.len());
        q.limit = 2;
        let mut request = PartitionRequest {
            generation: reader.generation(),
            query: q,
            scope: "code".into(),
            workers: 1,
            workspace: 4 << 20,
            decoded_bytes: 4 << 20,
            cursor: None,
        };
        // The partition cursor binds the original query. Only the budgeted reader uses offsets.
        let limit = request.query.limit;
        for offset in (0..expected.total.max(1)).step_by(limit) {
            let end = (offset + limit).min(expected.total);
            let chunk = &expected.hits[offset..end];
            let page = search_partitions(&store, &request, |_, _| true, || false)?;
            let q = &mut request.query;
            q.offset = offset;
            for got in [reader.search(q)?, page.result] {
                assert_eq!(got.generation, request.generation);
                assert_eq!(got.total, expected.total, "{}", q.text);
                assert_eq!(got.unique, expected.unique, "{}", q.text);
                assert_eq!(
                    serde_json::json!(got.hits),
                    serde_json::json!(chunk),
                    "{} at offset {}",
                    q.text,
                    q.offset
                );
            }
            q.offset = 0;
            request.cursor = page.next;
            assert_eq!(request.cursor.is_some(), end < expected.total);
        }
    }
    Ok(())
}

#[test]
fn mixed_field_pages_match_scan_across_refresh() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("store");
    let path = dir.path();
    let (mut scan, mut reader) = fixture(path, "simple-1")?;
    publish(path, &mut reader)?;
    check_pages(path, &mut reader, &scan)?;
    let updated = row("update", "other", "schedule kernel");
    let edits = Changes {
        records: vec![updated.clone()],
        delete: vec![Key {
            namespace: "code".into(),
            id: "delete".into(),
        }],
    };
    let generation = commit_ranges(path, reader.generation(), edits, || false)?;
    scan.upsert(updated)?;
    assert!(scan.purge("code", "delete"));
    assert_eq!(reader.refresh()?, generation);
    check_pages(path, &mut reader, &scan)?;
    publish(path, &mut reader)?;
    check_pages(path, &mut reader, &scan)
}

#[test]
fn mixed_run_postings_prune_and_check_case_aliases() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("store");
    let (scan, mut reader) = fixture(dir.path(), "simple-1")?;
    let mut db = Database::open(FileStore::open(dir.path())?, Options::default())?;
    let generation = db.publish_weighted_pages(reader.generation(), 32)?;
    assert_eq!(reader.refresh()?, generation);
    for text in [
        // A single trigram forces the probe to cover the leading case alias.
        &"kernel"[..3],
        &"istanbul"[..3],
        "gethttpclient",
        "XetYTTPClient",
        "GetQuartzRoute",
    ] {
        let mut q = Request::literal(text);
        q.fuzzy = text.starts_with('X');
        let want = scan.search(&q, |_, _| true)?;
        let (got, stats) = reader.search_with_diagnostics(&q)?;
        let d = stats.paged.expect("paged");
        assert_eq!(got.total, want.total, "{text}");
        assert_eq!(serde_json::json!(got.hits), serde_json::json!(want.hits));
        assert_eq!(d.fallback, None);
        assert_eq!(d.used, d.published);
        assert!(d.used > 0 && d.rows_examined < 10, "{text} {d:?}");
    }
    Ok(())
}

#[test]
fn uncertain_coverage_scans_instead_of_losing_matches() -> Result<(), Error> {
    for (analyser, text, fuzzy) in [
        ("simple-1", "schedulx", true),
        ("simple-2", "café", false),
        ("simple-2-full", "strasse", false),
    ] {
        let dir = tempfile::tempdir().expect("store");
        let (scan, mut reader) = fixture(dir.path(), analyser)?;
        publish(dir.path(), &mut reader)?;
        let mut q = Request::literal(text);
        q.fuzzy = fuzzy;
        let want = scan.search(&q, |_, _| true)?;
        let (got, stats) = reader.search_with_diagnostics(&q)?;
        let d = stats.paged.expect("paged");
        assert!(want.total > 0);
        assert_eq!(serde_json::json!(got.hits), serde_json::json!(want.hits));
        assert_eq!(d.fallback, Some("field_analyser"));
        assert_eq!(d.used, 0);
        assert!(d.published > 0 && d.unrestricted > 0);
    }
    Ok(())
}

#[test]
fn required_text_literals_prune_only_positive_branches() -> Result<(), Error> {
    let dir = tempfile::tempdir().expect("store");
    let path = dir.path();
    let (scan, _) = fixture(path, "simple-1")?;
    let allow = |_: &str, id: &str| id != "denied";
    let mut reader = CollectionReader::open(
        FileStore::open_readonly(path)?,
        OpenOptions {
            residency: Residency::Budgeted,
            budget: 4 << 20,
            ..OpenOptions::default()
        },
        allow,
    )?;
    let contains = |value: &str| Filter::Contains("text".into(), value.into());
    for published in [false, true] {
        if published {
            publish(path, &mut reader)?;
        }
        for syntax in [false, true] {
            let mut q = if syntax {
                Request::parse(r#""quartz" | "route""#)?
            } else {
                Request::literal("quartz")
            };
            q.fuzzy = !syntax;
            q.limit = 1;
            let required = if syntax {
                Filter::All(vec![
                    contains("quartz"),
                    Filter::All(vec![contains("route")]),
                ])
            } else {
                contains("quartz")
            };
            for (filter, mandatory) in [
                (required.clone(), true),
                (Filter::Not(Box::new(required.clone())), false),
                (Filter::Any(vec![required, contains("qu")]), false),
                (contains("qu"), false),
            ] {
                q.offset = 0;
                q.filter = filter;

                let want = scan.search(&q, allow)?;
                assert!(want.total > 0);
                for offset in 0..=want.total {
                    q.offset = offset;
                    let expected = scan.search(&q, allow)?;
                    let (got, stats) = reader.search_with_diagnostics(&q)?;
                    assert_eq!(got.total, expected.total);
                    assert_eq!(
                        serde_json::json!(got.hits),
                        serde_json::json!(expected.hits)
                    );
                    let d = stats.paged.expect("paged");
                    if published && mandatory {
                        assert!(d.used > 0 && d.rows_examined <= 5, "{d:?}");
                        assert_eq!(d.fallback, None);
                    } else {
                        assert_eq!(d.used, 0);
                        assert!(d.rows_examined > 300, "{d:?}");
                    }
                }
            }
        }
    }
    Ok(())
}
