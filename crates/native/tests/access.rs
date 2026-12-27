//! Resident oracle for the Go partition, placed and ranked batch fixture.
use indicis::{Index, Record, Request};

#[test]
fn restricted_pages() {
    let rows: Vec<Record> =
        serde_json::from_str(include_str!("../../../go/testdata/access.json")).expect("fixture");
    let mut index = Index::default();
    for row in rows {
        index.upsert(row).expect("insert");
    }
    let mut query = Request::literal("needle");
    query.limit = 1;
    query.group = Some("team".into());
    query.stats = Some("size".into());
    let full = index.search(&query, |_, _| true).expect("unrestricted");
    assert_eq!(full.hits[0].id, "0");
    for (offset, id) in ["1", "2"].iter().enumerate() {
        query.offset = offset;
        let page = index
            .search(&query, |ns, id| ns == "n" && matches!(id, "1" | "2"))
            .expect("restricted");
        assert_eq!(page.hits[0].id, *id);
        assert_eq!(page.total, 2);
        assert_eq!(page.groups["green"], 2);
        let summary = page.summary.expect("summary");
        assert_eq!((summary.count, summary.min), (2, 1));
    }
}
