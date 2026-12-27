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
    for text in ["first", "latest"] {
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
