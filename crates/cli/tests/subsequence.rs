//! Shared native ranking and candidate recall cases.
use indicis::{CandidateQuery, Error, Index, Record, Request, Segment, Segments};
use serde::Deserialize;
#[derive(Deserialize)]
struct Case {
    q: String,
    names: Vec<String>,
    want: Vec<String>,
    first: Vec<(usize, usize)>,
}

#[test]
fn subsequence() -> Result<(), Box<dyn std::error::Error>> {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../../go/testdata/subsequence.json"))?;
    for case in cases {
        let mut index = Index::default();
        let rows = || {
            case.names
                .iter()
                .enumerate()
                .map(|(i, s)| Record::new("n", i.to_string(), s))
        };
        for row in rows() {
            index.upsert(row)?;
        }
        let view = Segments::from_disjoint([Segment::build(rows(), [])?])?;
        let candidates = view
            .candidates(CandidateQuery::Subsequence(&case.q), |_, _| true, || false)
            .collect::<Result<Vec<_>, _>>()?;
        let q: Request = serde_json::from_value(
            serde_json::json!({"text":case.q,"highlight":true,"subsequence":true}),
        )?;
        let result = index.search(&q, |_, _| true)?;
        let ids: Vec<_> = result.hits.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids, case.want, "{}", case.q);
        for id in ids {
            assert!(candidates.contains(&("n", id)));
        }
        if let Some(h) = result.hits.first() {
            assert_eq!(
                h.spans.iter().map(|s| (s.start, s.end)).collect::<Vec<_>>(),
                case.first
            );
        }
        assert!(matches!(
            index.search_until(&q, |_, _| true, || true),
            Err(Error::Cancelled)
        ));
    }
    Ok(())
}
