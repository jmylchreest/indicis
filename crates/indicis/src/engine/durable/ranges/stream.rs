//! Sort by low routing bits first so each subtree consumes a contiguous run.
use super::super::{Index, Weights};
use super::{
    Arc, BASE, Database, Edits, Error, FileStore, MAX_DEPTH, Manifest, Map, Node, Options, Path,
    Record, TARGET, Writer, belongs, binary, children, divide, hash, latest, marker, publish, put,
    size,
};
use crate::external::Sort;
use std::{cmp::Reverse, iter::Peekable};

type Row = Result<(u64, Record), Error>;

pub(in crate::engine::durable) fn stage<I: IntoIterator<Item = Result<Record, Error>>>(
    weights: &Weights,
    input: I,
    scratch: &Path,
    routed: bool,
    cancel: &dyn Fn() -> bool,
) -> Result<(u64, impl Iterator<Item = Row> + use<I>), Error> {
    Index::new(weights.clone())?;
    let mut sort = Sort::new(scratch);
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
        let data = serde_json::to_string(&r).map_err(|_| Error::Invalid)?;
        let heap = data.len() + r.namespace.len() + r.id.len();
        sort.push(
            (
                bits,
                r.namespace.clone(),
                r.id.clone(),
                Reverse(count),
                data,
            ),
            heap,
        )?;
    }
    let mut previous = None;
    let rows = sort.finish()?.filter_map(move |item| {
        let (bits, ns, id, _, data) = match item {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let key = (ns, id);
        if previous.as_ref() == Some(&key) {
            return None;
        }
        previous = Some(key);
        Some(
            serde_json::from_str(&data)
                .map(|r| (bits.reverse_bits(), r))
                .map_err(|_| Error::Invalid),
        )
    });
    Ok((count, rows))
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
                Some(Err(_)) => return Err(Error::Unavailable),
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
