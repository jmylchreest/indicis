package indicis

import (
	"context"
	"sync"
	"time"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// CheckpointOptions groups separately synced batches into one visible generation.
type CheckpointOptions struct {
	Batches  int           // 1..65536 durable groups
	Bytes    int           // at least GroupOptions.Bytes and at most 63 MiB
	Interval time.Duration // positive, up to one minute after the first sync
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
	// Checkpoint requires Journalled and excludes Pipelined.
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
		if !o.Journalled || o.Pipelined || c.Batches < 1 || c.Batches > 65536 || c.Bytes < o.Bytes || c.Bytes > 63<<20 || c.Interval <= 0 || c.Interval > time.Minute {
			return nil, ErrInvalid
		}
		action = "group_checkpoint"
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
		req["checkpoint"] = map[string]any{"batches": c.Batches, "bytes": c.Bytes, "interval_ns": c.Interval, "incremental": o.Incremental}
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
	t := new(GroupTicket)
	req := map[string]any{
		"op":      "database_v1",
		"action":  "group_submit",
		"id":      w.id,
		"changes": c,
	}
	if timeout != 0 {
		req["action"] = "group_submit_wait"
		req["timeout_ns"] = timeout
	}
	_, err := native.DatabaseCall(context.Background(), req, &t.id)
	if err != nil {
		return nil, err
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
