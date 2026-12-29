//! Aggregate wall times. Directory sync is nested in the enclosing operations.
use super::super::reuse::{Bounds, Routes};
use super::{GroupWriter, Map, Mutex};
use std::time::Instant;

/// Cumulative diagnostics for one writer lease. Times overlap across workers.
#[derive(Clone, Copy, Default, Debug, serde::Serialize)]
pub struct GroupStats {
    /// Submissions admitted since open.
    pub accepted: u64,
    /// Submissions through the last completed publication barrier.
    pub published: u64,
    /// Largest number of admitted submissions awaiting publication.
    pub peak_backlog: u64,
    /// Largest encoded waiting queue.
    pub peak_queue_bytes: usize,
    /// Time from first admission to dequeue, summed over groups.
    pub queue_ns: u64,
    /// Durable groups journalled.
    pub journal_groups: u64,
    /// Checkpoint groups installed inline.
    pub inline_groups: u64,
    /// Successful inline-to-segmented transitions.
    pub journal_promotions: u64,
    /// New journal files and descriptor replacements synced before receipts.
    pub journal_files: u64,
    /// Encoded bytes installed for journal receipts, including replacements.
    pub journal_bytes: u64,
    /// Journal file installation and sync, including descriptor updates.
    pub journal_ns: u64,
    /// Async journal worker time waiting for the publisher to accept sealed slots.
    pub publisher_wait_ns: u64,
    /// Constructing immutable objects and staging the successor.
    pub stage_ns: u64,
    /// Reading and parsing routing nodes.
    pub routing_ns: u64,
    /// Reading, decoding and validating old leaves.
    pub leaf_read_ns: u64,
    /// Existing leaves visited by checkpoint rewrites, counting repeat visits.
    pub leaf_visits: u64,
    /// Different routing slots visited under this lease, up to 65,536.
    pub distinct_leaves: u64,
    /// Visits outside the bounded distinct slot set, including any repeats.
    pub untracked_leaf_visits: u64,
    /// Logical primary block fetches during construction, excluding publication verification.
    pub leaf_block_reads: u64,
    /// Stored bytes from those fetches, before outer decompression.
    pub leaf_read_bytes: u64,
    /// Decoded bytes of blocks that packing subsequently reused intact.
    pub leaf_reused_decoded_bytes: u64,
    /// Unchanged blocks carried forward without decoding during construction.
    pub leaf_skipped_blocks: u64,
    /// Peak charged bytes for retained key boundaries, excluding the distinct slot set.
    pub peak_leaf_route_bytes: u64,
    /// Uncompressed record block bytes read while rewriting leaves.
    pub leaf_decoded_bytes: u64,
    /// Binary record bytes encoded before compression during checkpoint construction.
    pub leaf_encoded_bytes: u64,
    /// Verified record blocks reused without encoding during checkpoint construction.
    pub reused_blocks: u64,
    /// Packing records including block creation, compression and indexing.
    pub pack_ns: u64,
    /// Binary record encoding before compression.
    pub encode_ns: u64,
    /// Applying the selected codec to binary record blocks.
    pub codec_ns: u64,
    /// Immutable object installation, including file sync.
    pub object_ns: u64,
    /// File sync within immutable object installation.
    pub object_sync_ns: u64,
    /// Newly installed physical immutable files, including bundles.
    pub object_files: u64,
    /// Newly installed logical immutable objects.
    pub objects: u64,
    /// Bytes in newly installed immutable files.
    pub object_bytes: u64,
    /// Locator page bytes written, including page headers and checksums.
    pub locator_bytes: u64,
    /// Verifying successors, excluding initial verification at open.
    pub verify_ns: u64,
    /// Successful file syncs across writer threads.
    pub file_syncs: u64,
    /// File sync time, including object and journal syncs.
    pub file_sync_ns: u64,
    /// Longest individual file sync.
    pub max_file_sync_ns: u64,
    /// Operation responsible for the longest file sync.
    pub max_file_sync_kind: &'static str,
    /// Successful directory syncs on platforms supporting them.
    pub directory_syncs: u64,
    /// Longest individual directory sync.
    pub max_directory_sync_ns: u64,
    /// Operation responsible for the longest directory sync.
    pub max_directory_sync_kind: &'static str,
    /// Directory sync time, also included in enclosing operations.
    pub directory_sync_ns: u64,
    /// Installation and sync of visible generation files.
    pub publication_ns: u64,
    /// Published generations.
    pub generations: u64,
    /// Time from first journal sync to durable visibility summed over generations.
    pub lag_ns: u64,
    /// Longest first-sync to durable visibility interval.
    pub max_lag_ns: u64,
}

#[derive(Default)]
pub(in super::super::super) struct Monitor(Mutex<State>, super::CheckpointLayout, bool);
#[derive(Default)]
struct State {
    stats: GroupStats,
    routes: Routes,
    seen: std::collections::BTreeSet<u64>,
    first: Map<u64, Instant>,
}

fn elapsed(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}
impl Monitor {
    pub(in super::super::super) fn snapshot(&self) -> GroupStats {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stats
    }
    pub(super) fn new(layout: super::CheckpointLayout, incremental: bool) -> Self {
        Self(Mutex::default(), layout, incremental)
    }
    pub(in super::super) const fn incremental(&self) -> bool {
        self.2
    }
    pub(in super::super) fn visit(&self, id: u64) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.stats.leaf_visits = state.stats.leaf_visits.saturating_add(1);
        if state.seen.len() < 65536 {
            state.seen.insert(id);
            state.stats.distinct_leaves = state.seen.len() as u64;
        } else if !state.seen.contains(&id) {
            state.stats.untracked_leaf_visits = state.stats.untracked_leaf_visits.saturating_add(1);
        }
    }
    pub(in super::super) fn take_bounds(&self, id: u64) -> Option<Bounds> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .routes
            .take(id)
    }
    pub(in super::super) fn retain_bounds(&self, id: u64, bounds: Bounds) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bytes = state.routes.retain(id, bounds);
        state.stats.peak_leaf_route_bytes = state.stats.peak_leaf_route_bytes.max(bytes as u64);
    }
    pub(in super::super) const fn parallel(&self) -> bool {
        self.1.parallel
    }
    pub(in super::super::super) const fn packed(&self) -> bool {
        self.1.packed
    }
    pub(in super::super::super) fn synced(
        &self,
        duration: std::time::Duration,
        kind: &'static str,
        directory: bool,
    ) {
        let ns = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let s = &mut state.stats;
        let (count, total, peak, operation) = if directory {
            (
                &mut s.directory_syncs,
                &mut s.directory_sync_ns,
                &mut s.max_directory_sync_ns,
                &mut s.max_directory_sync_kind,
            )
        } else {
            (
                &mut s.file_syncs,
                &mut s.file_sync_ns,
                &mut s.max_file_sync_ns,
                &mut s.max_file_sync_kind,
            )
        };
        if *count == 0 || ns > *peak {
            *peak = ns;
            *operation = kind;
        }
        *count = count.saturating_add(1);
        *total = total.saturating_add(ns);
        drop(state);
    }
    pub(in super::super::super) fn installed(
        &self,
        start: Instant,
        sync: std::time::Duration,
        bytes: usize,
        objects: u64,
    ) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let s = &mut state.stats;
        s.object_ns = s.object_ns.saturating_add(elapsed(start));
        s.object_sync_ns = s
            .object_sync_ns
            .saturating_add(u64::try_from(sync.as_nanos()).unwrap_or(u64::MAX));
        s.objects = s.objects.saturating_add(objects);
        s.object_files = s.object_files.saturating_add(1);
        s.object_bytes = s.object_bytes.saturating_add(bytes as u64);
        drop(state);
    }
    pub(in super::super::super) fn count(
        &self,
        amount: u64,
        field: impl FnOnce(&mut GroupStats) -> &mut u64,
    ) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let value = field(&mut state.stats);
        *value = value.saturating_add(amount);
        drop(state);
    }
    pub(in super::super::super) fn add(
        &self,
        start: Instant,
        field: impl FnOnce(&mut GroupStats) -> &mut u64,
    ) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let value = field(&mut state.stats);
        *value = value.saturating_add(elapsed(start));
        drop(state);
    }
    pub(super) fn inline(&self) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stats
            .inline_groups += 1;
    }
    pub(super) fn transition(&self) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stats
            .journal_promotions += 1;
    }
    pub(in super::super::super) fn logged(
        &self,
        next: u64,
        start: Instant,
        files: u64,
        bytes: usize,
    ) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.first.entry(next).or_insert_with(Instant::now);
        state.stats.journal_groups += 1;
        state.stats.journal_files = state.stats.journal_files.saturating_add(files);
        state.stats.journal_bytes = state.stats.journal_bytes.saturating_add(bytes as u64);
        state.stats.journal_ns = state.stats.journal_ns.saturating_add(elapsed(start));
    }
    pub(in super::super::super) fn visible(&self, next: u64, start: Instant) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(at) = state.first.remove(&next) {
            let lag = elapsed(at);
            state.stats.lag_ns = state.stats.lag_ns.saturating_add(lag);
            state.stats.max_lag_ns = state.stats.max_lag_ns.max(lag);
        }
        state.stats.generations += 1;
        state.stats.publication_ns = state.stats.publication_ns.saturating_add(elapsed(start));
    }
}

impl GroupWriter {
    /// Return a snapshot without forcing publication.
    #[must_use]
    pub fn stats(&self) -> GroupStats {
        let q = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        GroupStats {
            accepted: q.accepted,
            published: q.published,
            peak_queue_bytes: q.peak_queue_bytes,
            peak_backlog: q.peak_backlog,
            ..self.shared.monitor.snapshot()
        }
    }
}
