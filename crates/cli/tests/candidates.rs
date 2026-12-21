//! Shared Rust and pure Go candidate contract, exercised from the workspace.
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
