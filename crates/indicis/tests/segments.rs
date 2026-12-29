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

#[test]
fn paged_selectivity_and_legacy() {
    let mut bytes = Vec::new();
    let segment = Segment::build(
        (0..5000).map(|n| {
            let mut r = Record::new("a", n.to_string(), format!("λ lookup_{n}"));
            r.time = n;
            r
        }),
        [],
    )
    .expect("build");
    segment.write_paged(&mut bytes).expect("write");
    assert_eq!(&bytes[..5], b"INDP\x04");
    let mut legacy = bytes[..8].to_vec();
    legacy[4] = 1;
    let mut offset = 20;
    let mut first = true;
    let mut damaged = bytes.clone();
    while offset < bytes.len() {
        let size =
            u32::from_le_bytes(bytes[offset + 5..offset + 9].try_into().expect("length")) as usize;
        let end = offset + 13 + size;
        if bytes[offset] != 8 {
            legacy.extend(&bytes[offset..end]);
        }
        if bytes[offset] == 8 && first {
            damaged[offset + 13] ^= 1;
            first = false;
        }
        offset = end;
    }
    assert!(!first);
    assert!(Segment::read_paged(&damaged[..]).is_err());
    Segment::read_paged(&legacy[..]).expect("legacy");
    Segment::read_paged(&bytes[..]).expect("current");
    let mut db = Segments::default();
    db.append(segment).expect("append");
    for text in ["lookup_1234", "λ loo", "up_4", "λ 1234", "lookup_44444", ""] {
        let mut q = Request::literal(text);
        q.order = Order::Recent;
        let expected = keys(db.recent(&q, |_, _| true, || false).expect("reference"));
        for input in [&legacy, &bytes] {
            let got = Segments::default()
                .recent_paged(&input[..], &q, |_, _| true, || false)
                .expect("query");
            assert_eq!(keys(got), expected);
            let direct = Segments::default()
                .recent_seekable(std::io::Cursor::new(input), &q, |_, _| true, || false)
                .expect("seek");
            assert_eq!(keys(direct), expected);
        }
    }
}

#[test]
fn direct_reads_skip_irrelevant_payloads() {
    use std::io::{Cursor, Read, Seek, SeekFrom};
    struct Meter(Cursor<Vec<u8>>, usize);
    impl Read for Meter {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let n = self.0.read(out)?;
            self.1 += n;
            Ok(n)
        }
    }
    impl Seek for Meter {
        fn seek(&mut self, goal: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(goal)
        }
    }
    let mut bytes = Vec::new();
    Segment::build(
        (0..10000).map(|i| {
            let mut r = Record::new("host", i.to_string(), format!("deploy zone-{i}"));
            r.time = i;
            r
        }),
        [],
    )
    .expect("build")
    .write_paged(&mut bytes)
    .expect("write");
    let db = Segments::default();
    let mut q = Request::literal("zone-7234");
    q.order = Order::Recent;
    let want = db
        .recent_paged(&bytes[..], &q, |_, _| true, || false)
        .expect("stream");
    assert_eq!(want.len(), 1);
    let size = bytes.len();
    let mut meter = Meter(Cursor::new(bytes), 0);
    let got = db
        .recent_seekable(&mut meter, &q, |_, _| true, || false)
        .expect("direct");
    assert_eq!(keys(got), keys(want));
    assert!(meter.1 < size / 2);

    let mut bytes = meter.0.into_inner();
    bytes.pop();
    assert!(
        db.recent_seekable(Cursor::new(bytes), &q, |_, _| true, || false)
            .is_err()
    );
}

#[test]
fn grouped_search_skips_runs() {
    use std::io::{Cursor, Read, Seek, SeekFrom};
    struct Count(Cursor<Vec<u8>>, usize);
    impl Read for Count {
        fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(bytes)
        }
    }
    impl Seek for Count {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.1 += 1;
            self.0.seek(to)
        }
    }
    let records = (0..40000).map(|i| {
        let mut r = Record::new("a", i.to_string(), if i == 1 { "needle" } else { "common" });
        r.time = i;
        r
    });
    let mut data = Vec::new();
    Segment::build(records, [])
        .expect("build")
        .write_paged(&mut data)
        .expect("write");
    Segment::read_paged(data.as_slice()).expect("full check");
    let mut input = Count(Cursor::new(data), 0);
    let mut q = Request::literal("needle");
    q.order = Order::Recent;
    let got = Segments::default()
        .recent_seekable(&mut input, &q, |_, _| true, || false)
        .expect("search");
    assert_eq!(keys(got), [("a".to_owned(), "1".to_owned())]);
    assert!((1..=6).contains(&input.1), "{} seeks", input.1);
}

#[test]
fn independent_partitions_match_combined_scan() {
    use std::io::Cursor;
    let mut scan = Index::default();
    let mut parts = Vec::new();
    for part in 0..3 {
        let ids = (part..4500).step_by(3);
        let mut data = Vec::new();
        Segment::build(ids.clone().map(row), [])
            .expect("build")
            .write_paged(&mut data)
            .expect("base");
        for id in ids {
            scan.upsert(row(id)).expect("record");
        }
        let mut deltas = Segments::default();
        let deletion = Key {
            namespace: format!("w{part}"),
            id: part.to_string(),
        };
        scan.purge(&deletion.namespace, &deletion.id);
        let replacement = || Record::new(format!("w{part}"), (part + 3).to_string(), "edited");
        scan.upsert(replacement()).expect("replace");
        deltas
            .append(Segment::build([replacement()], [deletion]).expect("delta"))
            .expect("append");
        parts.push((deltas, data));
    }
    let allow = |_: &str, id: &str| !id.ends_with('8');
    for distinct in [true, false] {
        for text in ["", "git", "since=10", "edited", "missing"] {
            let mut q = Request::literal(text);
            q.order = Order::Recent;
            q.distinct = distinct;
            q.offset = usize::from(text != "edited") * 7;
            q.limit = 17;
            let expected = keys(scan.recent(&q, allow, || false).expect("scan"));
            let readers = parts
                .iter()
                .rev()
                .map(|(db, bytes)| (db, Cursor::new(bytes)));
            let got = Segments::recent_many(readers, &q, allow, || false).expect("merge");
            assert_eq!(keys(got), expected);
        }
    }
}

#[test]
fn partition_ties_and_invalidations() {
    use std::io::Cursor;
    let store = |name: &str| {
        let mut bytes = Vec::new();
        Segment::build([Record::new(name, "1", "match")], [])
            .expect("build")
            .write_paged(&mut bytes)
            .expect("write");
        bytes
    };
    let mut db = Segments::default();
    let first = store("z");
    let mut second = store("a");
    let mut q = Request::literal("match");
    q.order = Order::Recent;
    q.limit = 1;
    q.distinct = true;
    let readers = [(&db, Cursor::new(&first)), (&db, Cursor::new(&second))];
    let hits = Segments::recent_many(readers, &q, |_, _| true, || false).expect("tie");
    assert_eq!(keys(hits), [("a".to_owned(), "1".to_owned())]);
    let old = db.clone();
    db.append(Segment::build([row(3)], []).expect("delta"))
        .expect("change");
    assert!(matches!(
        Segments::recent_many([(&old, Cursor::new(&first))], &q, |_, _| true, || false),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        Segments::recent_many([(&db, Cursor::new(&first))], &q, |_, _| true, || true),
        Err(Error::Cancelled)
    ));
    let false_time = (-1_i64).to_le_bytes();
    second[8..16].copy_from_slice(&false_time);
    second[16..20].copy_from_slice(&crc32fast::hash(&false_time).to_le_bytes());
    assert!(Segment::read_paged(second.as_slice()).is_err());
}

#[test]
fn filter_uses_interned_text_and_extra_attributes() {
    let mut r = Record::new("a", "1", "git");
    r.tags.insert("kind".into(), vec!["command".into()]);
    r.nulls.insert("path".into());
    let mut db = Segments::default();
    let mut bytes = Vec::new();
    Segment::build([r], [])
        .expect("segment")
        .write_to(&mut bytes)
        .expect("encode");
    db.append(Segment::read_from(bytes.as_slice()).expect("decode"))
        .expect("append");
    let q:Request=serde_json::from_str(r#"{"order":"recent","filter":{"all":[{"eq":["text","git"]},{"eq":["kind","command"]},{"null":"path"}]}}"#).expect("query");
    assert_eq!(
        db.recent(&q, |_, _| true, || false)
            .expect("filtered")
            .len(),
        1
    );
}

#[test]
fn disjoint_layers_match_append_and_accept_later_updates() {
    let layers = || {
        (0..6).map(|n| {
            Segment::build(
                (0..40).map(|i| {
                    let mut r = row(40 * n + i);
                    r.time = i % 3;
                    r.text = format!("git log {}", i % 5);
                    r
                }),
                [],
            )
            .expect("build")
        })
    };
    let mut bulk = Segments::from_disjoint(layers()).expect("disjoint");
    let mut ordinary = Segments::default();
    for layer in layers() {
        ordinary.append(layer).expect("append");
    }
    let mut stale = bulk.clone();
    for updated in [false, true] {
        if updated {
            for view in [&mut bulk, &mut ordinary] {
                view.append(
                    Segment::build(
                        [row(1)],
                        [Key {
                            namespace: "w2".into(),
                            id: "2".into(),
                        }],
                    )
                    .expect("build"),
                )
                .expect("replace");
            }
            assert!(matches!(stale.count(), Err(Error::Cancelled)));
            assert!(matches!(
                stale.append(Segment::build([], []).expect("empty")),
                Err(Error::Cancelled)
            ));
        }
        assert_eq!(bulk.generation(), ordinary.generation());
        for distinct in [true, false] {
            let mut q = Request::literal("git");
            q.order = Order::Recent;
            q.limit = 100;
            q.distinct = distinct;
            q.filter = Filter::Range("exit".into(), 1, 3);
            let allow = |_: &str, id: &str| !id.ends_with('8');
            assert_eq!(
                keys(bulk.recent(&q, allow, || false).expect("bulk")),
                keys(ordinary.recent(&q, allow, || false).expect("append"))
            );
        }
    }
}

#[test]
fn disjoint_open_preserves_full_groups_until_an_update() -> Result<(), Error> {
    use std::sync::Arc;

    for n in [255, 256, 257] {
        let frames = (0..n)
            .map(|i| Segment::build([Record::new("ns", i.to_string(), "old")], []).map(Arc::new))
            .collect::<Result<Vec<_>, _>>()?;
        let mut view = Segments::from_disjoint_shared(frames.iter().cloned())?;
        assert_eq!(view.generation(), n as u64);
        assert_eq!(view.count()?, n);
        if n <= 256 {
            assert!(
                frames.iter().all(|frame| Arc::strong_count(frame) > 1),
                "opening {n} disjoint layers rebuilt the input"
            );
        } else {
            assert!(
                view.single().is_some(),
                "overflow should repack these small frames"
            );
        }
        let snapshot = view.clone();
        let delta = Arc::new(Segment::build(
            [Record::new("ns", "0", "updated")],
            [Key {
                namespace: "ns".into(),
                id: "1".into(),
            }],
        )?);
        if n <= 256 {
            assert!(matches!(
                view.append_projected(delta.clone()),
                Err(Error::Limit)
            ));
            assert!(snapshot.current(n as u64));
        }
        view.append_shared(delta)?;
        assert!(matches!(snapshot.count(), Err(Error::Cancelled)));
        assert_eq!(view.generation(), n as u64 + 1);
        assert_eq!(view.count()?, n - 1);
        let mut q = Request::literal("old");
        q.order = Order::Recent;
        q.limit = n;
        q.distinct = false;
        let hits = view.recent(&q, |_, _| true, || false)?;
        assert_eq!(hits.len(), n - 2);
        assert!(hits.iter().all(|k| k.id != "0" && k.id != "1"));
        view.compact()?;
        assert_eq!(keys(view.recent(&q, |_, _| true, || false)?), keys(hits));
    }
    Ok(())
}

#[test]
fn disjoint_checks_tombstones_namespaces_and_limit() {
    let layer = |ns| Segment::build([Record::new(ns, "1", "abc")], []).expect("build");
    let deleted = || {
        Segment::build(
            [],
            [Key {
                namespace: "a".into(),
                id: "1".into(),
            }],
        )
        .expect("delete")
    };
    assert!(matches!(
        Segments::from_disjoint([layer("a"), layer("a")]),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        Segments::from_disjoint([deleted(), layer("a")]),
        Err(Error::Invalid)
    ));
    assert_eq!(
        Segments::from_disjoint([deleted(), layer("b")])
            .expect("open")
            .count()
            .expect("count"),
        1
    );
    assert_eq!(
        Segments::from_disjoint((0..257).map(|_| Segment::build([], []).expect("empty")))
            .expect("repack")
            .generation(),
        257
    );
}

#[test]
fn history_candidates_match_visible_executions() -> Result<(), Error> {
    use indicis::CandidateQuery::{Prefix, Subsequence};
    let commands = [
        "git status",
        "Git Status",
        "git  status",
        "λGit",
        "git status",
        "echo",
    ];
    let mut db = Segments::from_disjoint([
        Segment::build(
            commands
                .iter()
                .enumerate()
                .map(|(i, text)| Record::new("a", i.to_string(), *text)),
            [],
        )?,
        Segment::build([Record::new("b", "0", "git status")], [])?,
    ])?;
    let collect = |view: &Segments, query: indicis::CandidateQuery<'_>| {
        let mut result = view
            .candidates(query, |ns, id| (ns, id) != ("a", "2"), || false)
            .map(|key| key.map(|(ns, id)| format!("{ns}{id}")))
            .collect::<Result<Vec<_>, _>>()?;
        result.sort();
        Ok::<_, Error>(result)
    };
    assert_eq!(collect(&db, Prefix("git "))?, ["a0", "a4", "b0"]);
    assert_eq!(collect(&db, Prefix("git  "))?, Vec::<String>::new());
    assert_eq!(collect(&db, Prefix("λ"))?, ["a3"]);
    assert_eq!(
        collect(&db, Prefix(""))?,
        ["a0", "a1", "a3", "a4", "a5", "b0"]
    );
    for needle in ["gst", "g", "G", "λ", "λg", "tt", "tsg", ""] {
        let actual = collect(&db, Subsequence(needle))?;
        for (i, text) in commands.iter().enumerate().filter(|(i, _)| *i != 2) {
            let mut chars = text.chars();
            let matches = needle
                .chars()
                .all(|c| chars.any(|x| x.eq_ignore_ascii_case(&c)));
            assert!(!matches || actual.contains(&format!("a{i}")));
            if text.is_ascii() && needle.is_ascii() {
                assert_eq!(actual.contains(&format!("a{i}")), matches);
            }
        }
    }
    db.append(Segment::build(
        [Record::new("a", "0", "echo")],
        [Key {
            namespace: "b".into(),
            id: "0".into(),
        }],
    )?)?;
    assert_eq!(collect(&db, Prefix("git "))?, ["a4"]);
    Ok(())
}

#[test]
fn history_candidates_stop_once_on_cancellation_or_update() -> Result<(), Error> {
    use indicis::CandidateQuery::Prefix;
    let mut db = Segments::from_disjoint([Segment::build(
        (0..2000).map(|i| Record::new("a", i.to_string(), "git")),
        [],
    )?])?;
    let view = db.clone();
    let stream = || view.candidates(Prefix("g"), |_, _| true, || false);
    assert_eq!(stream().collect::<Result<Vec<_>, _>>()?.len(), 2000);
    let mut checked = 0;
    let mut filtered = view.candidates(
        Prefix("g"),
        |_, _| {
            checked += 1;
            checked > 1
        },
        || false,
    );
    assert!(matches!(filtered.next(), Some(Ok(_))));
    drop(filtered);
    assert_eq!(checked, 2);
    let mut pending = stream();
    assert!(matches!(pending.next(), Some(Ok(_))));
    db.append(Segment::default())?;
    assert!(matches!(pending.next(), Some(Err(Error::Cancelled))));
    assert!(pending.next().is_none());
    let mut cancelled = db.candidates(Prefix("miss"), |_, _| true, || true);
    assert!(matches!(cancelled.next(), Some(Err(Error::Cancelled))));
    assert!(cancelled.next().is_none());
    Ok(())
}

#[test]
fn rotated_tombstones_survive_repacking() -> Result<(), Error> {
    let mut db = Segments::default();
    let text = "a".repeat(1 << 20);
    let parts = Segment::rotate(
        (0..8).map(|i| Record::new("n", i.to_string(), &text)),
        [Key {
            namespace: "n".into(),
            id: "7".into(),
        }],
    )?;
    assert!(parts.len() > 1);
    for part in parts {
        let mut bytes = Vec::new();
        part.write_to(&mut bytes)?;
        db.append(part)?;
    }
    for _ in 0..260 {
        db.append(Segment::build([Record::new("n", "0", "new")], [])?)?;
    }
    assert_eq!(db.count()?, 7);
    let mut base = Vec::new();
    Segment::build([Record::new("n", "7", "hidden")], [])?.write_paged(&mut base)?;
    let mut q = Request::literal("hidden");
    q.order = Order::Recent;
    assert!(
        db.recent_paged(base.as_slice(), &q, |_, _| true, || false)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn wide_merge_and_deep_distinct_page() -> Result<(), Error> {
    use std::io::Cursor;
    let mut dbs = Vec::new();
    let mut bases = Vec::new();
    for i in 0..257 {
        let mut db = Index::default();
        db.upsert(Record::new(format!("ns{i:03}"), "a", "hit"))?;
        dbs.push(db);
        let mut base = Vec::new();
        Segment::build(
            (0..40).map(|j| {
                Record::new(
                    format!("ns{i:03}"),
                    format!("{j:02}"),
                    format!("hit {}", i * 39 + j),
                )
            }),
            [],
        )?
        .write_paged(&mut base)?;
        bases.push(base);
    }
    let mut q = Request::literal("hit");
    q.offset = 256;
    q.limit = 1;
    let result = Index::search_many(&dbs.iter().collect::<Vec<_>>(), &q, |_, _| true)?;
    assert_eq!(result.hits[0].namespace, "ns256");
    assert_eq!(result.generations.len(), 257);
    q.order = Order::Recent;
    q.distinct = true;
    q.offset = 10000;
    let mut db = Segments::default();
    let page = Segments::recent_many(
        bases.iter().map(|b| (&db, Cursor::new(b))),
        &q,
        |_, _| true,
        || false,
    )?;
    assert_eq!(keys(page), vec![("ns256".into(), "16".into())]);
    let dir = std::env::temp_dir();
    let mut merge = indicis::RecentMerge::new(&q, &dir)?;
    merge.add(&db, Cursor::new(&bases[0]), |_, _| true, || false)?;
    db.append(Segment::build([], [])?)?;
    assert!(matches!(merge.finish(|| false), Err(Error::Cancelled)));
    Ok(())
}

#[test]
#[ignore = "release capacity probe for four million timeline records"]
fn rotate_large_timeline() -> Result<(), Error> {
    let rows = (0..4_000_001).map(|i| Record::new("n", format!("{i:07}"), "history"));
    let parts = Segment::rotate(rows, [])?;
    assert!(parts.len() > 1);
    let mut view = Segments::default();
    for part in parts {
        let mut bytes = Vec::new();
        part.write_to(&mut bytes)?;
        drop(part);
        view.append(Segment::read_from(bytes.as_slice())?)?;
    }
    assert_eq!(view.count()?, 4_000_001);
    let mut q = Request::literal("history");
    q.order = Order::Recent;
    q.limit = 3;
    q.offset = 3_999_998;
    let hits = view.recent(&q, |_, _| true, || false)?;
    assert_eq!(
        hits.iter().map(|k| k.id.as_str()).collect::<Vec<_>>(),
        ["3999998", "3999999", "4000000"]
    );
    Ok(())
}

#[test]
fn compact_preserves_opaque_attributes() -> Result<(), Error> {
    let mut row = Record::new("n", "id", "searchable");
    row.blobs.insert("raw".into(), vec![0, 255, 10]);
    let segment = Segment::build([row], [])?;
    let mut before = Vec::new();
    segment.write_to(&mut before)?;
    let mut layers = Segments::default();
    layers.append(Segment::read_from(before.as_slice())?)?;
    layers.compact()?;
    let mut after = Vec::new();
    layers
        .single()
        .ok_or(Error::Invalid)?
        .write_to(&mut after)?;
    assert_eq!(after, before);
    Ok(())
}
