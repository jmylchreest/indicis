package indicis

import (
	"context"
	"fmt"
	"sync"
	"time"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// CheckpointOptions groups separately synced batches into one visible generation.
type CheckpointOptions struct {
	AdaptiveJournal bool          // choose inline or segmented per checkpoint, incompatible with InlineJournal
	InlineJournal   bool          // replace a single coalesced journal on each durable receipt
	Packed          bool          // store small objects in indexed packs, requires compatible readers
	Parallel        bool          // allow two independent ranges to be constructed concurrently
	Batches         int           // 1..65536 durable groups
	Bytes           int           // at least GroupOptions.Bytes and at most 63 MiB
	Interval        time.Duration // positive, up to one minute after the first sync
}

// GroupOptions bounds each of the active and waiting batches.
type GroupOptions struct {
	Requests   int           // 1..65536
	Bytes      int           // 1..63 MiB of encoded edits
	Delay      time.Duration // up to one minute once the worker is free
	Journalled bool          // acknowledge synced journal before publication
	Pipelined  bool          // requires Journalled and overlaps one more group with verification
	// Incremental verifies the base once and then checks changed paths and leaves.
	// Requires Journalled and immutable files protected throughout the lease.
	Incremental bool
	// Checkpoint requires Journalled. Pipelined overlaps construction with the next journal.
	Checkpoint *CheckpointOptions
}

// GroupWriter holds an exclusive lease until Close. Share it between producers.
type GroupWriter struct {
	mu sync.RWMutex
	id native.DatabaseID
}

// OpenGroupWriter opens an existing v4 store. Recover any pending journal first.
func (NativeClient) OpenGroupWriter(ctx context.Context, path string, expected uint64, o GroupOptions) (*GroupWriter, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if o.Delay < 0 || o.Delay > time.Minute || o.Requests < 1 || o.Requests > 65536 || o.Bytes < 1 || o.Bytes > 63<<20 {
		return nil, ErrInvalid
	}
	if (o.Pipelined || o.Incremental) && !o.Journalled {
		return nil, ErrInvalid
	}
	action := "group_open"
	switch {
	case o.Checkpoint != nil:
		c := o.Checkpoint
		if (c.InlineJournal && c.AdaptiveJournal) || !o.Journalled || c.Batches < 1 || c.Batches > 65536 || c.Bytes < o.Bytes || c.Bytes > 63<<20 || c.Interval <= 0 || c.Interval > time.Minute {
			return nil, ErrInvalid
		}
		action = "group_checkpoint"
		if o.Pipelined {
			action = "group_background"
		}
	case o.Pipelined && o.Incremental:
		action = "group_pipeline_incremental"
	case o.Incremental:
		action = "group_incremental"
	case o.Pipelined:
		action = "group_pipeline"
	}
	w := new(GroupWriter)
	req := map[string]any{
		"op":         "database_v1",
		"action":     action,
		"path":       path,
		"expected":   expected,
		"requests":   o.Requests,
		"bytes":      o.Bytes,
		"delay_ns":   o.Delay,
		"journalled": o.Journalled,
	}
	if c := o.Checkpoint; c != nil {
		mode := "segmented"
		if c.InlineJournal {
			mode = "inline"
		} else if c.AdaptiveJournal {
			mode = "adaptive"
		}
		req["checkpoint"] = map[string]any{
			"batches": c.Batches, "bytes": c.Bytes, "interval_ns": c.Interval,
			"incremental": o.Incremental, "parallel": c.Parallel, "packed": c.Packed, "journal_mode": mode,
		}
	}
	_, err := native.DatabaseCall(context.Background(), req, &w.id)
	if err != nil {
		return nil, err
	}
	return w, nil
}

// GroupTicket represents volatile admission. Call Wait or Close exactly once.
type GroupTicket struct {
	mu sync.Mutex
	id native.DatabaseID
}

// Submit queues edits. Cancellation is checked before admission only.
// Later submissions override earlier edits to the same key within a group.
func (w *GroupWriter) Submit(ctx context.Context, c Changes) (*GroupTicket, error) {
	return w.SubmitWait(ctx, c, 0)
}

// SubmitWait waits for queue capacity for up to one minute after validation.
// Context cancellation is checked before entering the native call. A timeout
// leaves the edits unqueued. Bound concurrent callers to limit retained memory.
func (w *GroupWriter) SubmitWait(ctx context.Context, c Changes, timeout time.Duration) (*GroupTicket, error) {
	return w.admit(ctx, c, timeout, false)
}

// ErrQueueFull means the submission was not admitted. It also matches ErrLimit.
var ErrQueueFull = fmt.Errorf("indicis: writer queue full: %w", ErrLimit)

// TrySubmit distinguishes queue saturation from oversized edits. Only an
// ErrQueueFull admission failure is safe to retry. Cancellation is checked
// before the native call. The timeout bounds waiting for queue capacity.
func (w *GroupWriter) TrySubmit(ctx context.Context, c Changes, timeout time.Duration) (*GroupTicket, error) {
	return w.admit(ctx, c, timeout, true)
}

func (w *GroupWriter) admit(ctx context.Context, c Changes, timeout time.Duration, distinguish bool) (*GroupTicket, error) {
	if timeout < 0 || timeout > time.Minute {
		return nil, ErrInvalid
	}
	w.mu.RLock()
	defer w.mu.RUnlock()
	if w.id == 0 {
		return nil, ErrClosed
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if !c.validText() {
		return nil, ErrInvalid
	}
	t := new(GroupTicket)
	changes := c.frame()
	req := map[string]any{
		"op":      "database_v1",
		"action":  "group_submit",
		"id":      w.id,
		"changes": changes.Metadata,
	}
	if timeout != 0 {
		req["action"] = "group_submit_wait"
		req["timeout_ns"] = timeout
	}
	if distinguish {
		req["action"] = "group_try_submit"
		req["timeout_ns"] = timeout
	}
	_, err := native.DatabaseCall(context.Background(), native.Frame{Metadata: req, Rows: changes.Rows}, &t.id)
	if err != nil {
		return nil, err
	}
	if distinguish && t.id == 0 {
		return nil, ErrQueueFull
	}
	return t, nil
}

func groupReceipt(id native.DatabaseID, action string) (uint64, error) {
	if id == 0 {
		return 0, ErrClosed
	}
	var n uint64
	req := map[string]any{
		"op":     "database_v1",
		"action": action,
		"id":     id,
	}
	_, err := native.DatabaseCall(context.Background(), req, &n)
	return n, err
}

// Wait consumes the ticket at the configured durability boundary.
func (t *GroupTicket) Wait() (uint64, error) {
	t.mu.Lock()
	defer t.mu.Unlock()
	defer t.release()
	return groupReceipt(t.id, "group_wait")
}

func (t *GroupTicket) release() {
	if t.id != 0 {
		native.DropDatabase(t.id)
		t.id = 0
	}
}

// Close discards the receipt without cancelling the edits.
func (t *GroupTicket) Close() {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.release()
}

// Commit submits and waits for acknowledgement.
func (w *GroupWriter) Commit(ctx context.Context, c Changes) (uint64, error) {
	t, err := w.Submit(ctx, c)
	if err != nil {
		return 0, err
	}
	return t.Wait()
}

// Flush waits for publication through all previously admitted edits.
func (w *GroupWriter) Flush() (uint64, error) {
	w.mu.RLock()
	defer w.mu.RUnlock()
	return groupReceipt(w.id, "group_flush")
}

// Close flushes before releasing the lease, surfacing late publication errors.
func (w *GroupWriter) Close() error {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.id == 0 {
		return nil
	}
	_, err := groupReceipt(w.id, "group_flush")
	native.DropDatabase(w.id)
	w.id = 0
	return err
}

// GroupStats contains cumulative wall times and queue counts for one lease.
// Directory sync is included in enclosing operations. Concurrent times overlap.
type GroupStats struct {
	Accepted               uint64 `json:"accepted"`
	Published              uint64 `json:"published"`
	PeakBacklog            uint64 `json:"peak_backlog"`
	PeakQueueBytes         uint64 `json:"peak_queue_bytes"`
	QueueNS                uint64 `json:"queue_ns"`
	InlineGroups           uint64 `json:"inline_groups"`
	JournalPromotions      uint64 `json:"journal_promotions"`
	JournalFiles           uint64 `json:"journal_files"`
	JournalBytes           uint64 `json:"journal_bytes"`
	JournalGroups          uint64 `json:"journal_groups"`
	JournalNS              uint64 `json:"journal_ns"`
	PublisherWaitNS        uint64 `json:"publisher_wait_ns"`
	StageNS                uint64 `json:"stage_ns"`
	RoutingNS              uint64 `json:"routing_ns"`
	LeafReadNS             uint64 `json:"leaf_read_ns"`
	LeafVisits             uint64 `json:"leaf_visits"`
	DistinctLeaves         uint64 `json:"distinct_leaves"`
	UntrackedLeafVisits    uint64 `json:"untracked_leaf_visits"`
	LeafBlockReads         uint64 `json:"leaf_block_reads"`
	LeafReadBytes          uint64 `json:"leaf_read_bytes"`
	LeafReusedDecodedBytes uint64 `json:"leaf_reused_decoded_bytes"`
	LeafSkippedBlocks      uint64 `json:"leaf_skipped_blocks"`
	PeakLeafRouteBytes     uint64 `json:"peak_leaf_route_bytes"`
	LeafDecodedBytes       uint64 `json:"leaf_decoded_bytes"`
	LeafEncodedBytes       uint64 `json:"leaf_encoded_bytes"`
	ReusedBlocks           uint64 `json:"reused_blocks"`
	PackNS                 uint64 `json:"pack_ns"`
	EncodeNS               uint64 `json:"encode_ns"`
	CodecNS                uint64 `json:"codec_ns"`
	ObjectNS               uint64 `json:"object_ns"`
	ObjectSyncNS           uint64 `json:"object_sync_ns"`
	ObjectFiles            uint64 `json:"object_files"`
	Objects                uint64 `json:"objects"`
	ObjectBytes            uint64 `json:"object_bytes"`
	LocatorBytes           uint64 `json:"locator_bytes"`
	VerifyNS               uint64 `json:"verify_ns"`
	FileSyncs              uint64 `json:"file_syncs"`
	FileSyncNS             uint64 `json:"file_sync_ns"`
	MaxFileSyncNS          uint64 `json:"max_file_sync_ns"`
	MaxFileSyncKind        string `json:"max_file_sync_kind"`
	DirectorySyncs         uint64 `json:"directory_syncs"`
	MaxDirectorySyncNS     uint64 `json:"max_directory_sync_ns"`
	MaxDirectorySyncKind   string `json:"max_directory_sync_kind"`
	DirectorySyncNS        uint64 `json:"directory_sync_ns"`
	PublicationNS          uint64 `json:"publication_ns"`
	Generations            uint64 `json:"generations"`
	LagNS                  uint64 `json:"lag_ns"`
	MaxLagNS               uint64 `json:"max_lag_ns"`
}

// Stats samples the writer without flushing it.
func (w *GroupWriter) Stats() (GroupStats, error) {
	w.mu.RLock()
	defer w.mu.RUnlock()
	var stats GroupStats
	if w.id == 0 {
		return stats, ErrClosed
	}
	_, err := native.DatabaseCall(context.Background(), map[string]any{"op": "database_v1", "action": "group_stats", "id": w.id}, &stats)
	return stats, err
}
