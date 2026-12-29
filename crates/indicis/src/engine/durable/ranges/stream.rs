//! Sort by low routing bits first so each subtree consumes a contiguous run.
use super::super::{Index, Weights};
use super::{
    Arc, BASE, Database, Edits, Error, FileStore, MAX_DEPTH, Manifest, Map, Node, Options, Path,
    Record, TARGET, Writer, belongs, binary, children, divide, hash, latest, marker, publish, put,
    size,
};
use crate::external::frames::Frames;
use std::iter::Peekable;

type Row = Result<(u64, Record), Error>;

pub(in crate::engine::durable) fn stage<'a, I: IntoIterator<Item = Result<Record, Error>>>(
    weights: &Weights,
    input: I,
    scratch: &'a Path,
    routed: bool,
    cancel: &'a dyn Fn() -> bool,
) -> Result<(u64, impl Iterator<Item = Row> + use<'a, I>), Error> {
    Index::new(weights.clone())?;
    let mut sort = Frames::new(scratch, cancel);
    let mut count = 0_u64;
    for item in input {
        if count % 1024 == 0 && cancel() {
            return Err(Error::Cancelled);
        }
        let r = item?;
        weights.check_record(&r)?;
        count = count.checked_add(1).ok_or(Error::Limit)?;
        let bits = if routed {
            hash(&r.namespace, &r.id).reverse_bits()
        } else {
            0
        };
        sort.push(bits, count, &r)?;
    }
    Ok((count, sort.finish()?))
}

impl Writer<'_> {
    pub(super) fn consume(
        &mut self,
        id: u64,
        mut rows: Edits,
        leaf_rows: usize,
        input: &mut Peekable<impl Iterator<Item = Row>>,
    ) -> Result<Option<String>, Error> {
        self.check()?;
        let mut bytes = size(&rows);
        loop {
            if rows.len() > leaf_rows || (rows.len() > 1 && bytes > TARGET) {
                if marker(id).ilog2() >= MAX_DEPTH {
                    return Err(Error::Limit);
                }
                let [a, b] = children(id);
                let [left, right] = divide(id, rows);
                let node = Node::Branch([
                    self.consume(a, left, leaf_rows, input)?,
                    self.consume(b, right, leaf_rows, input)?,
                ]);
                return put(&mut self.db.store, id, node).map(Some);
            }
            match input.peek() {
                Some(Ok((bits, _))) if belongs(id, *bits) => (),
                Some(Err(error)) => return Err(*error),
                _ => return self.build(id, rows),
            }
            let (_, r) = input.next().ok_or(Error::Invalid)??;
            bytes = bytes.saturating_add(binary::estimated_size(&r));
            rows.insert((r.namespace.clone(), r.id.clone()), Some(Arc::new(r)));
        }
    }
}

/// Publish generation one with v4 routing, retaining only active ranges.
///
/// Use a fresh destination and a private scratch directory for plaintext runs.
/// Duplicate keys keep the last record. Upgrade readers before publishing.
///
/// # Errors
/// Rejects existing commits, invalid input, cancellation and storage failures.
/// Reopen after uncertain publication. Failed writes may leave orphan objects.
pub fn import_stream(
    path: impl AsRef<Path>,
    weights: Weights,
    input: impl IntoIterator<Item = Result<Record, Error>>,
    scratch: &Path,
    cancel: impl Fn() -> bool,
) -> Result<u64, Error> {
    import_stream_with_leaf_rows(path, weights, input, scratch, binary::ROWS, cancel)
}

/// Like [`import_stream`], with a smaller initial leaf target for scattered updates.
///
/// Existing branches survive range commits. Future edits can grow a leaf up to
/// the ordinary packing threshold. Smaller leaves increase routing and read IO.
///
/// # Errors
/// In addition to [`import_stream`] errors, rejects targets outside 1..=4096.
pub fn import_stream_with_leaf_rows(
    path: impl AsRef<Path>,
    weights: Weights,
    input: impl IntoIterator<Item = Result<Record, Error>>,
    scratch: &Path,
    leaf_rows: usize,
    cancel: impl Fn() -> bool,
) -> Result<u64, Error> {
    if !(1..=binary::ROWS).contains(&leaf_rows) {
        return Err(Error::Invalid);
    }
    let store = FileStore::open(path)?;
    if store.base.is_some() || latest(&store, &cancel)? != 0 || cancel() {
        return Err(Error::Cancelled);
    }
    let (_, rows) = stage(&weights, input, scratch, true, &cancel)?;
    let mut input = rows.peekable();
    let head = Manifest {
        compression: None,
        catalogue: None,
        version: 4,
        ranges: Map::new(),
        splits: vec![],
        summaries: None,
        generation: 1,
        weights,
        blocks: Map::new(),
        directory: Map::new(),
        postings: Map::new(),
    };
    let mut writer = Writer {
        block_rows: super::layout::target(&store)?,
        leaf_rows,
        db: Database::from_manifest(store, head, Options::default()),
        cancel: &cancel,
    };
    for slot in 0..BASE {
        let id = slot.reverse_bits() >> (64 - BASE.ilog2());
        if let Some(name) = writer.consume(id, Map::new(), leaf_rows, &mut input)? {
            writer.db.head.ranges.insert(id, name);
        }
    }
    if input.next().is_some() {
        return Err(Error::Invalid);
    }
    writer.db.head.compression = Some(writer.db.compression());
    writer.check()?;
    publish(&mut writer.db.store, &writer.db.head)?;
    Ok(1)
}

#[cfg(test)]
mod probe;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_spills_payload_once_across_small_fan_in() -> Result<(), Error> {
        let tmp = tempfile::tempdir().expect("scratch");
        let mut payload = 0;
        let input = (0..4096).map(|n| {
            let mut r = Record::new(
                "n\0é",
                format!("{}\n", n % 97),
                r#"{"text":"a\\b"}"#.repeat(256),
            );
            r.time = n;
            payload += serde_json::to_vec(&r).expect("json").len();
            Ok(r)
        });
        let (count, rows) = stage(&Weights::default(), input, tmp.path(), true, &|| false)?;
        assert_eq!(count, 4096);
        let live = rows.collect::<Result<Vec<_>, _>>()?;
        assert_eq!(live.len(), 97);
        for (_, r) in live {
            assert!(r.time >= 4096 - 97);
            assert_eq!(r.id, format!("{}\n", r.time % 97));
        }
        let stats = crate::external::frames::SCRATCH.take();
        assert!(stats.runs > 1);
        assert_eq!(stats.merges, 0);
        assert!(stats.initial_bytes < payload as u64 + 4096 * 64);
        Ok(())
    }

    #[test]
    fn binary_import_and_repack_use_raw_frames() -> Result<(), Error> {
        use crate::{RepackBudget, range_root, repack_range};
        let dir = tempfile::tempdir().expect("store");
        let scratch = tempfile::tempdir().expect("scratch");
        let path = dir.path();
        let ids = (0..)
            .map(|n| n.to_string())
            .filter(|id| range_root("n", id) == 0)
            .take(32);
        let input = ids.map(|id| {
            let mut row = Record::new("n", id, "item");
            let mut data = vec![255; 8192];
            data.extend_from_slice(row.id.as_bytes());
            row.blobs.insert("raw".into(), data);
            Ok(row)
        });
        crate::external::frames::SCRATCH.take();
        let mut head = import_stream_with_leaf_rows(
            path,
            Weights::default(),
            input,
            scratch.path(),
            128,
            || false,
        )?;
        let initial = crate::external::frames::SCRATCH.take();
        assert!((32 * 8192..32 * 8500).contains(&initial.initial_bytes));
        for (workspace, leaf_rows) in [(1, 4), (1 << 20, 128)] {
            let budget = RepackBudget {
                rows: 32,
                bytes: 1 << 20,
                write_bytes: 1 << 20,
                workspace,
                leaf_rows,
            };
            let report = repack_range(path, head, 0, budget, scratch.path(), || false)?;
            assert_eq!(report.generation, head + 1);
            head = report.generation;
            let stats = crate::external::frames::SCRATCH.take();
            if workspace == 1 {
                assert_eq!(stats.initial_bytes, initial.initial_bytes);
                assert!(stats.merges > 0);
            } else {
                assert_eq!(stats.runs, 0);
            }
            let mut db = Database::open(FileStore::open(path)?, Options::default())?;
            assert_eq!(
                db.walk_records(
                    head,
                    || false,
                    |row| {
                        let bytes = &row.blobs["raw"];
                        assert!(bytes[..8192].iter().all(|&v| v == 255));
                        assert_eq!(&bytes[8192..], row.id.as_bytes());
                        Ok(())
                    }
                )?,
                32
            );
        }
        Ok(())
    }
}
