//! Emit a one-record fixture for the independent Python format reader.
use indicis::{
    Changes, Record, SecondaryFields, Weights, build_secondary, extend_ranges, import_stream,
    pack_snapshot,
};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::path::PathBuf::from(std::env::args_os().nth(1).expect("new directory"));
    std::fs::create_dir(&root)?;
    let dir = root.join("db");
    std::fs::create_dir(&dir)?;
    let mut row = Record::new("a", "1", "abcd");
    row.numbers.insert("line".into(), -2);
    import_stream(&dir, Weights::default(), [Ok(row)], &root, || false).expect("import");
    pack_snapshot(&dir, root.join("data.pack"), 1, || false).expect("pack");
    let fields = SecondaryFields {
        keyword: "text".into(),
        numeric: "line".into(),
    };
    let digest =
        build_secondary(&dir, &root.join("field"), 1, &fields, || false).expect("secondary");
    std::fs::write(root.join("digest"), digest)?;
    let cover = indicis::CoverFields {
        label: "text".into(),
        number: "line".into(),
        select: std::collections::BTreeSet::new(),
    };
    let hash = indicis::build_cover(&dir, 1, &root.join("cover"), &cover, || false).expect("cover");
    std::fs::write(root.join("cover.sha"), hash)?;
    build_secondary(
        &dir,
        &root.join("keys"),
        1,
        &SecondaryFields::keys(),
        || false,
    )
    .expect("keys");
    let other = root.join("wal");
    std::fs::create_dir(&other)?;
    import_stream(
        &other,
        Weights::default(),
        [Ok(Record::new("a", "1", "seed"))],
        &root,
        || false,
    )
    .expect("import");
    for text in ["first", "latest"] {
        indicis::append_ranges(
            &other,
            1,
            &Changes {
                records: vec![Record::new("a", "1", text)],
                delete: vec![],
            },
            indicis::WalBudget {
                bytes: 4096,
                batches: 2,
            },
            || false,
        )
        .expect("append");
        extend_ranges(
            &dir,
            1,
            &Changes {
                records: vec![Record::new("a", "1", text)],
                delete: vec![],
            },
            || false,
        )
        .expect("extend");
    }
    Ok(())
}
