use super::{Arc, Error, Host, Record, Zeroizing};
use crate::INDEXES;
use indicis::{Batch, Diagnostics, Resident, ResidentOptions, Selection, Weights};
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum Action {
    Capabilities,
    BuildCapabilities,
    Compose {
        collections: Vec<indicis::composition::Collection>,
        limit: usize,
    },
    Memory {
        id: u64,
    },
    Resources {
        pool: Pool,
    },
    Usage {
        pool: Pool,
    },
    Configure {
        id: u64,
        options: ResidentOptions,
        #[serde(default)]
        cancellable: bool,
        pool: Option<Pool>,
        #[serde(default)]
        offload: Option<indicis::OffloadOptions>,
    },
    Explain {
        id: u64,
        query: Box<indicis::Request>,
        selection: Selection,
    },
    Search {
        id: u64,
        query: Box<indicis::Request>,
        selection: Selection,
        diagnostics: bool,
        #[serde(default)]
        cancellable: bool,
    },
    StreamRanges {
        #[serde(default)]
        weights: Box<Weights>,
        scratch: String,
        path: String,
        leaf_rows: usize,
    },
    Stream {
        #[serde(default)]
        weights: Box<Weights>,
        scratch: String,
        path: Option<String>,
    },
    Load {
        #[serde(default)]
        weights: Box<Weights>,
        count: usize,
        binary: bool,
    },
}

#[derive(Deserialize)]
pub(super) struct Pool {
    id: u64,
    limit: Option<usize>,
    limits: Option<indicis::ResourceLimits>,
    admission: Option<(indicis::ResourceLimits, usize)>,
}
impl Pool {
    pub(super) fn resolve(self) -> Result<Arc<indicis::MemoryBudget>, Error> {
        use std::{
            collections::BTreeMap,
            sync::{Mutex, Weak},
        };
        // A Go pool is an immutable numeric identity. Only snapshots and
        // in-progress requests own the allocation, never this lookup table.
        static POOLS: Mutex<BTreeMap<u64, Weak<indicis::MemoryBudget>>> =
            Mutex::new(BTreeMap::new());
        let budget = match (self.limit, self.limits, self.admission) {
            (Some(limit), None, None) => indicis::MemoryBudget::new(limit),
            (None, Some(limits), None) => indicis::MemoryBudget::with_limits(limits),
            (None, None, Some((limits, bytes))) => {
                indicis::MemoryBudget::with_limits(limits).with_workspace_limit(bytes)
            }
            _ => return Err(Error::Invalid),
        };
        let mut pools = POOLS.lock().map_err(|_| Error::Unavailable)?;
        pools.retain(|_, v| v.strong_count() != 0);
        let pool = pools
            .get(&self.id)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| Arc::new(budget));
        pools.insert(self.id, Arc::downgrade(&pool));
        drop(pools);
        Ok(pool)
    }
}

fn snapshot(id: u64) -> Result<Arc<Resident>, Error> {
    INDEXES
        .lock()
        .map_err(|_| Error::Unavailable)?
        .get(&id)
        .cloned()
        .ok_or(Error::Invalid)
}

pub(super) fn run(host: &Host, action: Action) -> Result<(), Error> {
    match action {
        Action::Capabilities => host.reply(&indicis::capabilities()),
        Action::BuildCapabilities => host.reply(&indicis::build_capabilities()),
        Action::Compose { collections, limit } => {
            host.reply(&indicis::composition::compose(&collections, limit)?)
        }
        Action::Memory { id } => host.reply(&snapshot(id)?.memory()),
        Action::Resources { pool } => host.reply(&pool.resolve()?.usage()),
        Action::Usage { pool } => host.reply(&pool.resolve()?.used()),
        Action::Configure {
            id,
            options,
            pool,
            offload,
            cancellable,
        } => {
            let old = snapshot(id)?;
            let mut base = match pool {
                Some(p) => old.with_budget(p.resolve()?),
                None => (*old).clone(),
            };
            if let Some(cfg) = offload {
                base = base.with_offload(indicis::OffloadPool::new(cfg)?);
            }
            let next = Arc::new(
                base.configured_until(options, || cancellable && host.send(7, "", &[]) != 0)?,
            );
            let mut indexes = INDEXES.lock().map_err(|_| Error::Unavailable)?;
            let slot = indexes.get_mut(&id).ok_or(Error::Invalid)?;
            if !Arc::ptr_eq(slot, &old) {
                return Err(Error::Cancelled);
            }
            *slot = next;
            drop(indexes);
            Ok(())
        }
        Action::Explain {
            id,
            query,
            selection,
        } => host.reply(&snapshot(id)?.explain(&query, &selection)?),
        Action::Search {
            id,
            query,
            selection,
            diagnostics,
            cancellable,
        } => {
            let mut stats = diagnostics.then(Diagnostics::default);
            // Amortise the foreign callback across row-level checkpoints.
            let checks = std::cell::Cell::new(0_u32);
            let result =
                snapshot(id)?.search_with_until(&query, &selection, stats.as_mut(), || {
                    if !cancellable {
                        return false;
                    }
                    let count = checks.get();
                    checks.set(count.wrapping_add(1));
                    count.is_multiple_of(64) && host.send(7, "", &[]) != 0
                })?;
            if cancellable && host.send(7, "", &[]) != 0 {
                return Err(Error::Cancelled);
            }
            let start = diagnostics.then(Instant::now);
            let mut output = Zeroizing::new(b"{\"result\":".to_vec());
            serde_json::to_writer(&mut *output, &result).map_err(|_| Error::Invalid)?;
            if let Some(t) = start {
                output.extend_from_slice(b",\"encode_ns\":");
                output.extend_from_slice(elapsed(t).to_string().as_bytes());
                output.extend_from_slice(b",\"diagnostics\":");
                serde_json::to_writer(&mut *output, &stats).map_err(|_| Error::Invalid)?;
            }
            output.push(b'}');
            if output.len() > 64 << 20 {
                return Err(Error::Limit);
            }
            if host.send(0, "", &output) != 0 {
                return Err(Error::Unavailable);
            }
            Ok(())
        }
        Action::Stream {
            weights,
            scratch,
            path,
        } => stream(host, *weights, &scratch, path.as_deref(), None),
        Action::StreamRanges {
            weights,
            scratch,
            path,
            leaf_rows,
        } => stream(host, *weights, &scratch, Some(&path), Some(leaf_rows)),
        Action::Load {
            weights,
            count,
            binary,
        } => load(host, *weights, count, binary),
    }
}

fn elapsed(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

#[derive(Default, Serialize)]
struct Load {
    id: u64,
    bytes: usize,
    frames: u32,
    decode_ns: u64,
    build_ns: u64,
}

// Staging belongs to the synchronous call. An error or unwind drops all
// decoded rows without leaving an externally reachable staging handle.
fn load(host: &Host, weights: Weights, count: usize, binary: bool) -> Result<(), Error> {
    let mut stats = Load::default();
    let mut remaining = count;
    let mut pending = Vec::new().into_iter();
    let start = Instant::now();
    let rows = std::iter::from_fn(|| {
        if let Some(row) = pending.next() {
            return Some(Ok(row));
        }
        if remaining == 0 {
            return None;
        }
        let Ok(data) = host.file(&stats.frames.to_string()) else {
            return Some(Err(Error::Invalid));
        };
        let frame = Zeroizing::new(data.into_inner());
        stats.bytes += frame.len();
        if stats.bytes > 512 << 20 {
            return Some(Err(Error::Limit));
        }
        let now = Instant::now();
        let mut decoded = Vec::new();
        if let Err(e) = decode(&frame, stats.frames, binary, remaining, &mut decoded) {
            return Some(Err(e));
        }
        stats.frames += 1;
        stats.decode_ns += elapsed(now);
        remaining -= decoded.len();
        pending = decoded.into_iter();
        pending.next().map(Ok)
    });
    let index = if count > 65536 {
        Resident::from_stream(weights, rows, &std::env::temp_dir(), || false)?
    } else {
        Resident::from_batch(Batch {
            version: 1,
            weights,
            records: rows.collect::<Result<_, _>>()?,
            queries: Vec::new(),
        })?
    };
    stats.build_ns = elapsed(start).saturating_sub(stats.decode_ns);
    if host
        .file("publish")
        .map_err(|_| Error::Cancelled)?
        .into_inner()
        != b"commit"
    {
        return Err(Error::Cancelled);
    }
    register(host, index, stats)
}

fn stream(
    host: &Host,
    weights: Weights,
    scratch: &str,
    path: Option<&str>,
    target: Option<usize>,
) -> Result<(), Error> {
    let mut stats = Load::default();
    let start = Instant::now();
    let mut pending = Vec::new().into_iter();
    let rows = std::iter::from_fn(|| {
        if let Some(r) = pending.next() {
            return Some(Ok(r));
        }
        // Each window contains at most 32 frames of at most 16 MiB.
        // Sequence numbers span windows to reject replay or reordering.
        let key = format!("{}/{}", stats.frames / 32, stats.frames % 32);
        let Ok(data) = host.file(&key) else {
            return Some(Err(Error::Invalid));
        };
        let frame = Zeroizing::new(data.into_inner());
        if frame.as_slice() == b"commit" {
            return None;
        }
        let mut decoded = Vec::new();
        let now = Instant::now();
        if let Err(e) = decode(&frame, stats.frames, false, 65536, &mut decoded) {
            return Some(Err(e));
        }
        stats.decode_ns += elapsed(now);
        let Some(bytes) = stats.bytes.checked_add(frame.len()) else {
            return Some(Err(Error::Limit));
        };
        let Some(next) = stats.frames.checked_add(1) else {
            return Some(Err(Error::Limit));
        };
        stats.bytes = bytes;
        stats.frames = next;
        pending = decoded.into_iter();
        pending.next().map(Ok)
    });
    let cancel = || host.send(7, "", &[]) != 0;
    if let Some(dir) = path {
        let generation = match target {
            Some(n) => indicis::import_stream_with_leaf_rows(
                dir,
                weights,
                rows,
                scratch.as_ref(),
                n,
                cancel,
            ),
            None => indicis::import_stream(dir, weights, rows, scratch.as_ref(), cancel),
        }?;
        return host.reply(&generation);
    }
    let index = Resident::from_stream(weights, rows, scratch.as_ref(), cancel)?;
    if cancel() {
        return Err(Error::Cancelled);
    }
    stats.build_ns = elapsed(start).saturating_sub(stats.decode_ns);
    register(host, index, stats)
}

fn register(host: &Host, index: Resident, mut stats: Load) -> Result<(), Error> {
    stats.id = crate::register(index)?;
    if let Err(e) = host.reply(&stats) {
        INDEXES
            .lock()
            .map_err(|_| Error::Unavailable)?
            .remove(&stats.id);
        return Err(e);
    }
    Ok(())
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8], Error> {
    input.split_off(..n).ok_or(Error::Invalid)
}
fn number(input: &mut &[u8]) -> Result<u32, Error> {
    Ok(u32::from_le_bytes(
        take(input, 4)?.try_into().map_err(|_| Error::Invalid)?,
    ))
}
fn field<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], Error> {
    let n = number(input)?;
    take(input, n as usize)
}
fn string(input: &mut &[u8]) -> Result<String, Error> {
    std::str::from_utf8(field(input)?)
        .map(str::to_owned)
        .map_err(|_| Error::Invalid)
}
fn decode(
    mut input: &[u8],
    seq: u32,
    binary: bool,
    left: usize,
    rows: &mut Vec<Record>,
) -> Result<(), Error> {
    if input.len() > 16 << 20 {
        return Err(Error::Limit);
    }
    let magic = take(&mut input, 4)?;
    let framed = !binary && magic == b"IRS1";
    if (!framed && magic != if binary { b"IRB1" } else { b"IRJ1" })
        || number(&mut input)? != seq
        || number(&mut input)? as usize != input.len()
        || input.is_empty()
    {
        return Err(Error::Invalid);
    }
    if framed {
        for _ in 0..left {
            rows.push(Record::decode_frame(field(&mut input)?)?);
            if input.is_empty() {
                return Ok(());
            }
        }
        return Err(Error::Invalid);
    }
    if !binary {
        let mut chunk: Vec<Record> = serde_json::from_slice(input).map_err(|_| Error::Invalid)?;
        if chunk.is_empty() || chunk.len() > left {
            return Err(Error::Invalid);
        }
        rows.append(&mut chunk);
        return Ok(());
    }
    let end = rows.len() + left;
    while !input.is_empty() {
        if rows.len() >= end {
            return Err(Error::Invalid);
        }
        let namespace = string(&mut input)?;
        let id = string(&mut input)?;
        let text = string(&mut input)?;
        let time = i64::from_le_bytes(
            take(&mut input, 8)?
                .try_into()
                .map_err(|_| Error::Invalid)?,
        );
        let extra = field(&mut input)?;
        let mut row = if extra.is_empty() {
            Record::default()
        } else {
            Record::decode_frame(extra)?
        };
        row.namespace = namespace;
        row.id = id;
        row.text = text;
        row.time = time;
        rows.push(row);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_strict() {
        #[derive(Deserialize)]
        struct Case {
            name: String,
            frame: Vec<u8>,
        }
        let cases: Vec<Case> = serde_json::from_str(include_str!(
            "../../../../go/internal/native/testdata/resident-frames.json"
        ))
        .expect("fixtures");
        for case in &cases {
            let mut rows = Vec::new();
            let seq = u32::from(case.name == "repeat");
            assert_eq!(
                decode(&case.frame, seq, true, 1, &mut rows).is_ok(),
                case.name == "valid",
                "{}",
                case.name
            );
        }
        let mut frame = cases[0].frame.clone();
        let mut rows = Vec::new();
        decode(&frame, 0, true, 1, &mut rows).expect("valid");
        assert_eq!(rows[0].text, "c");
        for end in 0..frame.len() {
            assert!(decode(&frame[..end], 0, true, 1, &mut rows).is_err());
        }
        assert!(decode(&frame, 1, true, 1, &mut rows).is_err());
        assert!(decode(&frame, 0, false, 1, &mut rows).is_err());
        frame[16] = 255;
        assert!(decode(&frame, 0, true, 1, &mut rows).is_err());
        assert!(matches!(
            decode(&vec![0; (16 << 20) + 1], 0, true, 1, &mut rows),
            Err(Error::Limit)
        ));
    }
}
