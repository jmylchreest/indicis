//! Join the parallel legacy maps in depth-first routing order. The source
//! commit is streamed through the checksum before publishing any tree pages.
use super::super::{Block, LIMIT, codec};
use super::{
    BASE, Digest, Error, FileStore, MAX_DEPTH, Manifest, Node, Sha256, children, directory,
    generation, marker, postings, put,
};
use crate::external::Sort;
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{DeserializeSeed, Error as _, MapAccess, SeqAccess, Visitor},
};
use std::io::{self, BufReader, Read};
use std::iter::Peekable;

// Reversing the low hash bits puts a branch before its zero child (the
// numeric id breaks that tie), followed by the whole one subtree.
type Item = (u64, u64, u64, String);
const SPLIT: u64 = 0;
const DIR: u64 = 1;
const SUMMARY: u64 = 2;
const POST: u64 = 3;
const BLOCK: u64 = 4;
struct Section<'a, 'b> {
    sort: &'a mut Sort<'b, Item>,
    kind: u64,
    bucket: Option<u64>,
}
impl Section<'_, '_> {
    fn add<E: serde::de::Error>(
        &mut self,
        id: u64,
        kind: u64,
        value: &impl Serialize,
    ) -> Result<(), E> {
        if id >= (1 << (MAX_DEPTH + 1)) - BASE {
            return Err(E::custom("range id"));
        }
        let key = ((id + BASE) ^ marker(id)).reverse_bits();
        let payload = serde_json::to_string(value).map_err(E::custom)?;
        let bytes = payload.len();
        self.sort
            .push((key, id, kind, payload), bytes)
            .map_err(E::custom)
    }
}
impl<'de> DeserializeSeed<'de> for Section<'_, '_> {
    type Value = bool;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
        if self.kind == SPLIT || self.bucket.is_some() {
            d.deserialize_seq(self)
        } else if self.kind == SUMMARY {
            d.deserialize_any(self)
        } else {
            d.deserialize_map(self)
        }
    }
}
impl<'de> Visitor<'de> for Section<'_, '_> {
    type Value = bool;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("routing entries")
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<bool, A::Error> {
        if self.kind == SUMMARY {
            return Err(A::Error::custom("summary map"));
        }
        if let Some(id) = self.bucket {
            let mut order = BLOCK;
            while let Some(block) = seq.next_element::<Block>()? {
                block.validate().map_err(A::Error::custom)?;
                self.add(id, order, &block)?;
                order += 1;
            }
            if order == BLOCK {
                return Err(A::Error::custom("empty leaf"));
            }
        } else {
            let mut prev = None;
            while let Some(id) = seq.next_element::<u64>()? {
                if id >= (1 << MAX_DEPTH) - BASE || prev.is_some_and(|p| id <= p) {
                    return Err(A::Error::custom("split order"));
                }
                self.add(id, SPLIT, &())?;
                prev = Some(id);
            }
        }
        Ok(true)
    }
    fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<bool, A::Error> {
        while let Some(id) = map.next_key::<u64>()? {
            match self.kind {
                BLOCK => {
                    map.next_value_seed(Section {
                        sort: self.sort,
                        kind: BLOCK,
                        bucket: Some(id),
                    })?;
                }
                SUMMARY => {
                    let bits = map.next_value::<Vec<u64>>()?;
                    if bits.len() != 256 {
                        return Err(A::Error::custom("summary length"));
                    }
                    self.add(id, SUMMARY, &bits)?;
                }
                POST => self.add(id, POST, &map.next_value::<postings::PostingEntry>()?)?,
                _ => self.add(id, DIR, &map.next_value::<directory::DirEntry>()?)?,
            }
        }
        Ok(true)
    }
}

struct Header<'a, 'b>(&'a mut Sort<'b, Item>);
impl<'de> Visitor<'de> for Header<'_, '_> {
    type Value = Manifest;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ranked root")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Manifest, A::Error> {
        let mut fields = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if fields.contains_key(&key) {
                return Err(A::Error::custom("duplicate root field"));
            }
            let value = match key.as_str() {
                "splits" | "directory" | "summaries" | "postings" | "blocks" => {
                    let kind = match key.as_str() {
                        "splits" => SPLIT,
                        "directory" => DIR,
                        "summaries" => SUMMARY,
                        "postings" => POST,
                        _ => BLOCK,
                    };
                    let present = map.next_value_seed(Section {
                        sort: self.0,
                        kind,
                        bucket: None,
                    })?;
                    if !present {
                        serde_json::Value::Null
                    } else if kind == SPLIT {
                        serde_json::json!([])
                    } else {
                        serde_json::json!({})
                    }
                }
                "version" | "ranges" | "weights" | "generation" | "compression" | "catalog" => {
                    map.next_value()?
                }
                _ => return Err(A::Error::custom("unknown root field")),
            };
            fields.insert(key, value);
        }
        serde_json::from_value(serde_json::Value::Object(fields)).map_err(A::Error::custom)
    }
}

struct Checksum<'a> {
    file: std::io::Take<std::fs::File>,
    hash: Sha256,
    cancel: &'a dyn Fn() -> bool,
    stopped: bool,
}
impl Read for Checksum<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.cancel)() {
            self.stopped = true;
            return Err(io::Error::other("cancelled"));
        }
        let n = self.file.read(buf)?;
        self.hash.update(&buf[..n]);
        Ok(n)
    }
}

fn header(
    store: &FileStore,
    n: u64,
    sort: &mut Sort<'_, Item>,
    cancel: &dyn Fn() -> bool,
) -> Result<Manifest, Error> {
    let name = generation(n);
    let size = store.size(&name)?;
    if size > LIMIT {
        return Err(Error::Limit);
    }
    let mut file = std::fs::File::open(store.path(&name)?).map_err(|_| Error::Unavailable)?;
    let mut expected = [0; 32];
    file.read_exact(&mut expected).map_err(|_| Error::Invalid)?;
    let mut source = Checksum {
        file: file.take(LIMIT - 31),
        hash: Sha256::new(),
        cancel,
        stopped: false,
    };
    let mut parser =
        serde_json::Deserializer::from_reader(BufReader::with_capacity(65536, &mut source));
    let result = (&mut parser)
        .deserialize_map(Header(sort))
        .and_then(|root| parser.end().map(|()| root));
    if source.stopped {
        return Err(Error::Cancelled);
    }
    let root = result.map_err(|_| Error::Invalid)?;
    if source.file.limit() == 0
        || source.hash.finalize()[..] != expected
        || root.generation != n
        || !(1..=4).contains(&root.version)
        || (root.version == 1 && root.summaries.is_some())
    {
        return Err(Error::Invalid);
    }
    if let Some(level) = root.compression {
        codec::check(level)?;
    }
    super::validate(&root)?;
    crate::Index::new(root.weights.clone())?;
    Ok(root)
}

struct Build<'a, I: Iterator<Item = Result<Item, Error>>> {
    items: Peekable<I>,
    store: &'a mut FileStore,
    cancel: &'a dyn Fn() -> bool,
    splits: bool,
    version: u8,
    summaries: bool,
    compression: u32,
}
impl<I: Iterator<Item = Result<Item, Error>>> Build<'_, I> {
    fn kind(&mut self, id: u64) -> Option<u64> {
        self.items
            .peek()?
            .as_ref()
            .ok()
            .filter(|item| item.1 == id)
            .map(|item| item.2)
    }
    fn next<T: for<'de> Deserialize<'de>>(&mut self) -> Result<T, Error> {
        let (_, _, _, data) = self.items.next().ok_or(Error::Invalid)??;
        serde_json::from_str(&data).map_err(|_| Error::Invalid)
    }
    fn node(&mut self, id: u64) -> Result<Option<String>, Error> {
        if (self.cancel)() {
            return Err(Error::Cancelled);
        }
        let Some(kind) = self.kind(id) else {
            return Ok(None);
        };
        let node = if kind == SPLIT {
            self.splits = true;
            self.next::<()>()?;
            let [a, b] = children(id);
            Node::Branch([self.node(a)?, self.node(b)?])
        } else {
            let mut directory = None;
            let mut summary = None;
            let mut posting = None;
            if self.version > 1 && kind == DIR {
                let entry: directory::DirEntry = self.next()?;
                entry.validate()?;
                if entry.count > entry.rows {
                    return Err(Error::Invalid);
                }
                directory = Some(entry);
            }
            if self.kind(id) == Some(SUMMARY) {
                summary = Some(self.next()?);
            }
            if self.kind(id) == Some(POST) {
                let entry: postings::PostingEntry = self.next()?;
                entry.validate()?;
                posting = Some(entry);
            }
            if self.version == 1 {
                let mut order = BLOCK;
                let mut builder = directory::Inline::default();
                while self.kind(id) == Some(order) {
                    let block = self.next()?;
                    builder.add(self.store, block, self.compression)?;
                    order += 1;
                }
                directory = Some(builder.finish(self.store, self.compression)?);
            }
            if summary.is_some() != self.summaries {
                return Err(Error::Invalid);
            }
            Node::Leaf {
                directory: directory.ok_or(Error::Invalid)?,
                summary,
                posting,
            }
        };
        put(self.store, id, node).map(Some)
    }
}

pub(super) fn read(
    store: &mut FileStore,
    n: u64,
    cancel: &dyn Fn() -> bool,
) -> Result<Manifest, Error> {
    let scratch = std::env::temp_dir();
    let mut sort = Sort::new(&scratch);
    let mut root = header(store, n, &mut sort, cancel)?;
    root.catalogue = None;
    let mut build = Build {
        items: sort.finish()?.peekable(),
        store,
        cancel,
        splits: false,
        version: root.version,
        summaries: root.summaries.is_some(),
        compression: root.compression.unwrap_or(codec::DEFAULT),
    };
    if root.version != 4 {
        for i in 0_u64..BASE {
            let id = i.reverse_bits() >> (64 - 5);
            if let Some(name) = build.node(id)? {
                root.ranges.insert(id, name);
            }
        }
        if build.splits != (root.version == 3) {
            return Err(Error::Invalid);
        }
        root.version = 4;
    }
    if build.items.next().transpose()?.is_some() {
        return Err(Error::Invalid);
    }
    Ok(root)
}
