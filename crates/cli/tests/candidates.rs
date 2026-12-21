//! Shared Rust and Go candidate contract, exercised from the workspace.
use indicis::{CandidateQuery, Key, Record, Segment, Segments};
use serde::Deserialize;

#[derive(Deserialize)]
struct Fixture {
    records: Vec<Record>,
    updates: Vec<Record>,
    deletes: Vec<Key>,
    deny: Key,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    mode: String,
    text: String,
    want: Vec<String>,
}

#[test]
fn candidate_contract() -> Result<(), Box<dyn std::error::Error>> {
    let f: Fixture = serde_json::from_str(include_str!("../../../go/testdata/candidates.json"))?;
    let mut view = Segments::from_disjoint([Segment::build(f.records, [])?])?;
    view.append(Segment::build(f.updates, f.deletes)?)?;
    for case in f.cases {
        let query = match case.mode.as_str() {
            "prefix" => CandidateQuery::Prefix(&case.text),
            "subsequence" => CandidateQuery::Subsequence(&case.text),
            _ => panic!("unknown mode"),
        };
        let allow = |ns: &str, id: &str| ns != f.deny.namespace || id != f.deny.id;
        let mut ids = Vec::new();
        for key in view.candidates(query, allow, || false) {
            let (ns, id) = key?;
            assert_eq!(ns, "a");
            ids.push(id);
        }
        ids.sort_unstable();
        assert_eq!(ids, case.want, "{query:?}");
    }
    Ok(())
}

#[test]
fn batched_candidates_match_iterator() -> Result<(), indicis::Error> {
    let rows = (0..5200).map(|i| Record::new("shell", i.to_string(), format!("cmd {}", i % 2600)));
    let mut view = Segments::from_disjoint([Segment::build(rows, [])?])?;
    view.append(Segment::build([Record::new("shell", "1", "updated")], [])?)?;
    let groups: Vec<Vec<_>> = view.execution_groups().map(Iterator::collect).collect();
    let allow = |_: &str, id: &str| !id.ends_with('3');
    for query in [
        CandidateQuery::Prefix("cmd 2"),
        CandidateQuery::Subsequence("cd"),
        CandidateQuery::Prefix("updated"),
    ] {
        let expected = view
            .candidates(query, allow, || false)
            .collect::<Result<Vec<_>, _>>()?;
        let mut next = 0;
        let start = std::cell::Cell::new(0);
        let mut actual = Vec::new();
        view.candidate_batches(
            query,
            |flags| {
                start.set(next);
                for flag in flags {
                    *flag = u8::from(groups[next].iter().any(|&(ns, id)| allow(ns, id)));
                    next += 1;
                }
                true
            },
            |flags| {
                for (i, flag) in flags.iter().enumerate() {
                    if *flag != 0 {
                        actual.extend(
                            groups[start.get() + i]
                                .iter()
                                .copied()
                                .filter(|&(ns, id)| allow(ns, id)),
                        );
                    }
                }
                true
            },
        )?;
        assert_eq!(expected, actual);
        assert_eq!(next, groups.len());
    }
    Ok(())
}
