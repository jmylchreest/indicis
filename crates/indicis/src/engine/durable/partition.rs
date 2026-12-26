//! Parallel, exact search over a single retained logical generation.
use super::super::{Candidate, Record, finish, query::Plan};
use super::{
    Arc, Block, Database, Deserialize, Digest, Error, Manifest, Request, Results, Serialize,
    Sha256, Storage, binary, decode, decode_root, directory, generation, grams_possible,
    read_block,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

pub(super) fn summary(blocks: &[Block]) -> Vec<u64> {
    let mut bits = vec![0; 256];
    for b in blocks {
        for (dst, src) in bits.iter_mut().zip(&b.grams) {
            *dst |= src;
        }
    }
    bits
}

impl<S: Storage> Database<S> {
    /// Publish or remove root-level trigram summaries. Enabling this option
    /// requires updated readers and promotes inline roots to paged directories.
    /// # Errors
    /// Rejects stale generations, oversized manifests and storage failures.
    pub fn partition_summaries(&mut self, expected: u64, enabled: bool) -> Result<u64, Error> {
        self.check(expected)?;
        if self.head.summaries.is_some() == enabled {
            return Ok(expected);
        }
        let mut next = self.head.clone();
        next.version = next.version.max(2);
        next.summaries = enabled.then(Default::default);
        self.advance(next)
    }
}

/// A page request against an exact, caller-retained generation.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartitionRequest {
    /// Positive generation held for the full traversal.
    pub generation: u64,
    /// Host identity for this collection and access policy, including revision.
    pub scope: String,
    /// Repeat the original query unchanged for every page.
    pub query: Request,
    /// Maximum simultaneous workers, between one and sixteen.
    pub workers: usize,
    /// Aggregate decoded primary byte allowance per page.
    pub decoded_bytes: usize,
    /// Estimated bytes for retained matches and global ranking.
    pub workspace: usize,
    /// Opaque continuation from the preceding response.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// Trusted diagnostic counters. These can reveal pre-authorisation data.
#[derive(Debug, Default, Serialize)]
pub struct PartitionStats {
    /// Number of populated partitions.
    pub partitions: usize,
    /// Partitions skipped without opening directories.
    pub pruned: usize,
    /// Worker threads launched.
    pub workers: usize,
    /// Directory objects read.
    pub directories: usize,
    /// Child subtrees rejected before opening them.
    pub subtrees_pruned: usize,
    /// Primary blocks read.
    pub blocks: usize,
    /// Total decoded primary bytes.
    pub decoded_bytes: usize,
    /// Estimated retained working bytes charged.
    pub workspace: usize,
}

/// An exact global result page with optional continuation.
#[derive(Serialize)]
pub struct PartitionPage {
    /// Counts and aggregations precede pagination.
    pub result: Results,
    /// Absent at the end of the traversal.
    pub next: Option<String>,
    /// Operator diagnostics.
    pub stats: PartitionStats,
}

fn cursor(binding: &Sha256, offset: usize) -> String {
    let mut h = binding.clone();
    h.update((offset as u64).to_le_bytes());
    crate::digest_path(&format!("p1-{offset}-"), &h.finalize(), "")
}

fn continuation(request: &PartitionRequest, root: &[u8]) -> Result<(Sha256, usize), Error> {
    let mut h = Sha256::new();
    h.update(Sha256::digest(root));
    h.update(Sha256::digest(request.scope.as_bytes()));
    let query =
        zeroize::Zeroizing::new(serde_json::to_vec(&request.query).map_err(|_| Error::Invalid)?);
    h.update(&*query);
    let mut offset = request.query.offset;
    if let Some(token) = &request.cursor {
        offset = token
            .split('-')
            .nth(1)
            .and_then(|v| v.parse().ok())
            .ok_or(Error::Expired)?;
        if cursor(&h, offset) != *token {
            return Err(Error::Expired);
        }
    }
    Ok((h, offset))
}

struct Work<'a, 's, S, F> {
    resolve: &'a (dyn Fn(u64) -> Result<&'s S, Error> + Sync),
    root: &'a Manifest,
    request: &'a PartitionRequest,
    allow: &'a F,
    slots: Vec<u64>,
    index: AtomicUsize,
    stop: AtomicBool,
    decoded: AtomicUsize,
    workspace: AtomicUsize,
}

struct Match {
    record: Arc<Record>,
    lexical: Option<f64>,
    proximity: f64,
    similarity: Option<f64>,
}

impl Match {
    fn candidate(&self) -> Candidate<'_> {
        Candidate {
            r: self.record.as_ref().into(),
            lexical: self.lexical,
            similarity: self.similarity,
            proximity: self.proximity,
            frequency: 0,
            score: 0.,
            ranks: [0; 2],
        }
    }
}

#[derive(Default)]
struct Output {
    matches: Vec<Match>,
    stats: PartitionStats,
}

fn charge(left: &AtomicUsize, bytes: usize) -> Result<(), Error> {
    let mut old = left.load(Relaxed);
    loop {
        let next = old.checked_sub(bytes).ok_or(Error::Limit)?;
        match left.compare_exchange_weak(old, next, Relaxed, Relaxed) {
            Ok(_) => return Ok(()),
            Err(value) => old = value,
        }
    }
}

impl<S: Storage, F: Fn(&str, &str) -> bool> Work<'_, '_, S, F> {
    fn scan(&self) -> Result<Output, Error> {
        let mut out = Output::default();
        let q = &self.request.query;
        let w = &self.root.weights;
        let plan = q.plan_for(w)?;
        while let Some(&slot) = self.slots.get(self.index.fetch_add(1, Relaxed)) {
            if self.stop.load(Relaxed) {
                break;
            }
            let store = (self.resolve)(slot)?;
            if let Some(blocks) = self.root.blocks.get(&slot) {
                self.blocks(store, slot, blocks, &plan, &mut out)?;
                continue;
            }
            let mut todo = vec![self.root.directory[&slot].clone()];
            while let Some(entry) = todo.pop() {
                if self.stop.load(Relaxed) {
                    break;
                }
                out.stats.directories += 1;
                if entry.tree {
                    for child in directory::read_node(store, &entry)? {
                        if child.possible(q, w) {
                            todo.push(child.entry);
                        } else {
                            out.stats.subtrees_pruned += 1;
                        }
                    }
                } else {
                    self.blocks(
                        store,
                        slot,
                        &directory::read(store, &entry)?,
                        &plan,
                        &mut out,
                    )?;
                }
            }
        }
        Ok(out)
    }

    fn blocks(
        &self,
        store: &S,
        slot: u64,
        blocks: &[Block],
        plan: &Plan,
        out: &mut Output,
    ) -> Result<(), Error> {
        let q = &self.request.query;
        let w = &self.root.weights;
        for block in blocks {
            if self.stop.load(Relaxed) {
                break;
            }
            block.validate()?;
            if !block.possible(q, w) {
                continue;
            }
            let raw = read_block(store, block)?;
            charge(&self.decoded, raw.len())?;
            out.stats.blocks += 1;
            let rows = decode(&raw, block)?;
            let mut scratch = Vec::with_capacity(1);
            for record in &rows {
                if self.stop.load(Relaxed) {
                    break;
                }
                let (ns, id) = (&record.namespace, &record.id);
                w.check_record(record)?;
                if self.root.route(ns, id) != slot {
                    return Err(Error::Invalid);
                }
                if q.namespaces.as_ref().is_some_and(|set| !set.contains(ns))
                    || !(self.allow)(ns, id)
                {
                    continue;
                }
                Candidate::append(&mut scratch, record, q, w, plan)?;
                if let Some(c) = scratch.pop() {
                    // Charge retained attributes, both candidate representations
                    // and space for the global text and ranking tables.
                    charge(
                        &self.workspace,
                        binary::estimated_size(record).saturating_add(1024),
                    )?;
                    out.matches.push(Match {
                        record: Arc::clone(record),
                        lexical: c.lexical,
                        similarity: c.similarity,
                        proximity: c.proximity,
                    });
                }
            }
        }
        Ok(())
    }
}

fn execute<S: Storage + Sync, F: Fn(&str, &str) -> bool + Sync>(
    work: &Work<'_, '_, S, F>,
    cancel: &impl Fn() -> bool,
) -> Result<Output, Error> {
    std::thread::scope(|scope| {
        let count = work.request.workers.min(work.slots.len());
        let (send, receive) = std::sync::mpsc::channel();
        for _ in 0..count {
            let send = send.clone();
            if std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    let result = work.scan();
                    if result.is_err() {
                        work.stop.store(true, Relaxed);
                    }
                    let _ = send.send(result);
                })
                .is_err()
            {
                work.stop.store(true, Relaxed);
                return Err(Error::Unavailable);
            }
        }
        drop(send);
        let mut out = Output::default();
        out.stats.workers = count;
        // Keep host cancellation callbacks on the calling thread.
        loop {
            if cancel() {
                work.stop.store(true, Relaxed);
                return Err(Error::Cancelled);
            }
            let part = match receive.recv_timeout(std::time::Duration::from_millis(4)) {
                Ok(value) => value?,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            };
            out.stats.directories += part.stats.directories;
            out.stats.subtrees_pruned += part.stats.subtrees_pruned;
            out.stats.blocks += part.stats.blocks;
            out.matches.extend(part.matches);
        }
        Ok(out)
    })
}

/// Search every eligible partition of a retained snapshot. Use an immutable
/// source or hold a lease. Keep the access predicate stable within a scope.
///
/// # Errors
/// Rejects invalid or expired continuations, resource exhaustion, cancellation
/// and missing or damaged required data. Never returns partial worker results.
pub fn search_partitions(
    store: &(impl Storage + Sync),
    request: &PartitionRequest,
    allow: impl Fn(&str, &str) -> bool + Sync,
    cancel: impl Fn() -> bool,
) -> Result<PartitionPage, Error> {
    if cancel() {
        return Err(Error::Cancelled);
    }
    validate(request)?;
    let bytes = store.get(&generation(request.generation))?;
    routed(store, &bytes, |_| Ok(store), request, allow, cancel)
}

pub(super) fn validate(request: &PartitionRequest) -> Result<(), Error> {
    if request.generation == 0
        || request.scope.is_empty()
        || request.scope.len() > 1024
        || !(1..=16).contains(&request.workers)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(super) fn routed<'a, S: Storage + Sync + 'a>(
    store: &S,
    bytes: &[u8],
    resolve: impl Fn(u64) -> Result<&'a S, Error> + Sync,
    request: &PartitionRequest,
    allow: impl Fn(&str, &str) -> bool + Sync,
    cancel: impl Fn() -> bool,
) -> Result<PartitionPage, Error> {
    let root = super::ranges::expand(decode_root(bytes, request.generation)?, |name| {
        if cancel() {
            return Err(Error::Cancelled);
        }
        store.get(name)
    })?;
    let q = &request.query;
    let plan = q.plan_for(&root.weights)?;
    if !q.minimum_revisions.is_empty() {
        return Err(Error::Unavailable);
    }
    let (binding, offset) = continuation(request, bytes)?;
    let slots: Vec<_> = root
        .blocks
        .keys()
        .chain(root.directory.keys())
        .copied()
        .filter(|id| {
            root.summaries
                .as_ref()
                .is_none_or(|s| grams_possible(&s[id], q, &root.weights))
        })
        .collect();
    let work = Work {
        resolve: &resolve,
        root: &root,
        request,
        allow: &allow,
        slots,
        index: AtomicUsize::new(0),
        stop: AtomicBool::new(false),
        decoded: AtomicUsize::new(request.decoded_bytes),
        workspace: AtomicUsize::new(request.workspace),
    };
    let Output {
        mut matches,
        mut stats,
    } = execute(&work, &cancel)?;
    if cancel() {
        return Err(Error::Cancelled);
    }
    stats.partitions = root.blocks.len() + root.directory.len();
    stats.pruned = stats.partitions - work.slots.len();
    stats.decoded_bytes = request.decoded_bytes - work.decoded.load(Relaxed);
    stats.workspace = request.workspace - work.workspace.load(Relaxed);
    // Match the scan oracle's accumulation order, including frecency sums.
    matches.sort_unstable_by(|a, b| {
        a.record
            .namespace
            .cmp(&b.record.namespace)
            .then_with(|| a.record.id.cmp(&b.record.id))
    });
    if matches.windows(2).any(|pair| {
        pair[0].record.namespace == pair[1].record.namespace
            && pair[0].record.id == pair[1].record.id
    }) {
        return Err(Error::Invalid);
    }
    let rows = matches.iter().map(Match::candidate).collect();
    let result = finish(rows, q, &root.weights, root.generation, offset, &plan)?;
    if cancel() {
        return Err(Error::Cancelled);
    }
    let end = offset.checked_add(result.hits.len()).ok_or(Error::Limit)?;
    let available = if q.distinct {
        result.unique
    } else {
        result.total
    };
    let next = (!result.hits.is_empty() && end < available).then(|| cursor(&binding, end));
    Ok(PartitionPage {
        result,
        next,
        stats,
    })
}
