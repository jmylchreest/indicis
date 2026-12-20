//! Differential tests for compact immutable segments.
use indicis::{Error, Filter, Index, Key, Order, Record, Request, Segment, Segments};
fn row(n: i64) -> Record {
    let mut r = Record::new(
        format!("w{}", n % 3),
        n.to_string(),
        format!("λ git log --since={} /tmpα", n % 117),
    );
    r.time = n * 13 % 51;
    r.numbers.insert("exit".into(), n % 4);
    r
}
fn keys(page: Vec<Key>) -> Vec<(String, String)> {
    page.into_iter().map(|k| (k.namespace, k.id)).collect()
}
#[test]
fn same_as_scan() {
    let mut scan = Index::default();
    let mut db = Segments::default();
    for start in [0, 1200, 2400] {
        for i in start..start + 1200 {
            scan.upsert(row(i)).expect("write");
        }
        let seg = Segment::build((start..start + 1200).map(row), []).expect("segment");
        let mut bytes = Vec::new();
        seg.write_to(&mut bytes).expect("encode");
        db.append(Segment::read_from(bytes.as_slice()).expect("decode"))
            .expect("append");
    }
    let replace = || Record::new("w1", "1", "other");
    scan.upsert(replace()).expect("upsert");
    scan.purge("w2", "2");
    db.append(
        Segment::build(
            [replace()],
            [Key {
                namespace: "w2".into(),
                id: "2".into(),
            }],
        )
        .expect("delta"),
    )
    .expect("update");
    for compact in [false, true] {
        if compact {
            db.compact().expect("compact");
        }
        for distinct in [false, true] {
            for text in [
                "",
                "λ",
                "git",
                "--since=11 log",
                "no-match",
                "/tmpα",
                "λ git",
                "/tmpα 7",
                "other",
                "log --since=108",
            ] {
                let mut q = Request::literal(text);
                q.order = Order::Recent;
                q.distinct = distinct;
                q.limit = 19;
                for skip in [0, 2] {
                    q.offset = skip;
                    if skip > 0 {
                        q.filter = Filter::Range("exit".into(), 1, 2);
                        q.namespaces = Some(["w1".into(), "w2".into()].into());
                    }
                    let allow = |_: &str, id: &str| !id.ends_with('8');
                    let actual = db.recent(&q, allow, || false).expect("page");
                    let expected = scan.recent(&q, allow, || false).expect("scan");
                    assert_eq!(keys(actual), keys(expected), "{text}");
                }
            }
        }
    }
}
#[test]
fn rejects_corruption() {
    let segment = Segment::build([row(1), row(2)], []).expect("segment");
    let mut bytes = Vec::new();
    segment.write_to(&mut bytes).expect("write");
    for i in 0..bytes.len() {
        assert!(Segment::read_from(&bytes[..i]).is_err());
        let mut bad = bytes.clone();
        bad[i] ^= 1;
        assert!(Segment::read_from(&bad[..]).is_err(), "byte {i}");
    }
    bytes.push(0);
    assert!(Segment::read_from(&bytes[..]).is_err());
}
#[test]
fn invalidation_and_backfill() {
    let mut db = Segments::default();
    db.append(Segment::build([row(1), row(1), row(118)], []).expect("segment"))
        .expect("append");
    let mut q = Request::literal("since=1");
    q.order = Order::Recent;
    q.distinct = true;
    assert_eq!(
        db.recent(&q, |_, id| id == "1", || false).expect("query")[0].id,
        "1"
    );
    let old = db.clone();
    db.append(
        Segment::build(
            [],
            [Key {
                namespace: "w1".into(),
                id: "1".into(),
            }],
        )
        .expect("delete"),
    )
    .expect("append");
    assert!(matches!(
        old.recent(&q, |_, _| true, || false),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        db.recent(&q, |_, _| true, || true),
        Err(Error::Cancelled)
    ));
    assert_eq!(db.recent(&q, |_, _| true, || false).expect("page").len(), 1);
}

#[test]
fn range_probe_only_needs_directory() {
    let segment = Segment::build((0..5000).map(row), []).expect("segment");
    let mut bytes = Vec::new();
    segment.write_to(&mut bytes).expect("encode");
    for (term, possible) in [
        ("λ git", true),
        ("λ", true),
        ("missing", false),
        ("λ git missing", false),
    ] {
        let mut q = Request::literal(term);
        q.order = Order::Recent;
        let mut cursor = std::io::Cursor::new(&bytes);
        assert_eq!(
            Segment::might_match(&mut cursor, &q).expect("probe"),
            possible
        );
        assert!(cursor.position() < (bytes.len() / 4) as u64);
    }
}

#[test]
fn byte_order_and_duplicate_keys() {
    let ids = [
        "same-prefix-child",
        "same-prefix",
        "a\0",
        "a",
        "a\0\0",
        "ξξξξ1",
        "ξξξξ2",
        "𐐨",
        "same-prefix",
    ];
    let records = ids.iter().map(|&id| Record::new("ns", id, "event"));
    let seg = Segment::build(records, []).expect("keys");
    let mut bytes = Vec::new();
    seg.write_to(&mut bytes).expect("encode");
    let mut db = Segments::default();
    db.append(Segment::read_from(bytes.as_slice()).expect("read"))
        .expect("publish");
    let mut q = Request::literal("event");
    q.order = Order::Recent;
    let page = db.recent(&q, |_, _| true, || false).expect("matches");
    let mut expected = ids.to_vec();
    expected.sort_unstable();
    expected.dedup();
    assert_eq!(
        page.iter().map(|k| k.id.as_str()).collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn ranked_pages_match_complete_order() {
    let mut db = Index::default();
    for i in 0..2000 {
        db.upsert(row(i)).expect("record");
    }
    for distinct in [false, true] {
        for order in [
            Order::Relevance,
            Order::Recent,
            Order::Frequency,
            Order::Frecency(99),
            Order::Desc("exit".into()),
        ] {
            let mut q = Request::literal("git");
            q.distinct = distinct;
            q.order = order;
            q.limit = 2500;
            let full = db.search(&q, |_, _| true).expect("complete");
            for offset in [0, 37, 116, 1999, usize::MAX] {
                q.limit = 5;
                q.offset = offset;
                let page = db.search(&q, |_, _| true).expect("page");
                assert_eq!(page.total, full.total);
                assert_eq!(page.unique, full.unique);
                assert!(
                    page.hits.iter().map(|h| &h.id).eq(full
                        .hits
                        .iter()
                        .skip(offset)
                        .take(5)
                        .map(|h| &h.id))
                );
            }
        }
    }
}

#[test]
fn sparse_postings_cross_block_and_varint_boundaries() {
    let mut rows = Vec::new();
    let mut reference = Index::default();
    for i in 0..20_000 {
        let text = if matches!(i, 0 | 1 | 200 | 19000) {
            format!("☃{i} needle")
        } else {
            format!("log service-{i}")
        };
        let make = || {
            let mut record = Record::new("w", i.to_string(), text.clone());
            record.time = i;
            record
        };
        reference.upsert(make()).expect("row");
        rows.push(make());
    }
    let segment = Segment::build(rows, []).expect("build");
    let mut bytes = Vec::new();
    segment.write_to(&mut bytes).expect("write");
    let mut db = Segments::default();
    db.append(Segment::read_from(&bytes[..]).expect("read"))
        .expect("publish");
    for term in [
        "☃",
        "needle",
        "19000 ☃",
        "-19999",
        "-150 -999",
        "vice-10",
        "log 120",
    ] {
        let mut req = Request::literal(term);
        req.order = Order::Recent;
        let expected = reference.recent(&req, |_, _| true, || false).expect("scan");
        assert_eq!(
            keys(db.recent(&req, |_, _| true, || false).expect("query")),
            keys(expected)
        );
    }
}

#[test]
fn paged_overlay_matches_scan() {
    let mut db = Index::default();
    for i in 0..8000 {
        db.upsert(row(i)).expect("base");
    }
    let segment = Segment::build((0..8000).map(row), []).expect("base");
    let mut bytes = Vec::new();
    segment.write_paged(&mut bytes).expect("write");
    let mut deltas = Segments::default();
    let changed = || Record::new("w1", "1", "changed");
    db.upsert(changed()).expect("replace");
    db.purge("w2", "2");
    deltas
        .append(
            Segment::build(
                [changed(), row(9000)],
                [Key {
                    namespace: "w2".into(),
                    id: "2".into(),
                }],
            )
            .expect("seg"),
        )
        .expect("append");
    db.upsert(row(9000)).expect("update");
    for text in ["git", "λ", "--since=1", "absent", "changed", ""] {
        for distinct in [false, true] {
            let mut q = Request::literal(text);
            q.order = Order::Recent;
            q.distinct = distinct;
            q.limit = 11;
            let mut input = std::io::Cursor::new(&bytes);
            let actual = deltas
                .recent_paged(&mut input, &q, |_, _| true, || false)
                .expect("read");
            assert_eq!(
                keys(actual),
                keys(db.recent(&q, |_, _| true, || false).expect("scan"))
            );
            if text == "git" {
                assert!(input.position() < bytes.len() as u64);
            }
            q.offset = 3;
            q.filter = Filter::Range("exit".into(), 1, 2);
            let allow = |ns: &str, id: &str| ns != "w1" && !id.ends_with('7');
            assert_eq!(
                keys(
                    deltas
                        .recent_paged(std::io::Cursor::new(&bytes), &q, allow, || false)
                        .expect("read")
                ),
                keys(db.recent(&q, allow, || false).expect("scan"))
            );
        }
    }
    for i in [0, 8, bytes.len() / 2, bytes.len() - 1] {
        let mut bad = bytes.clone();
        bad[i] ^= 1;
        assert!(Segment::read_paged(&bad[..]).is_err());
    }
}
