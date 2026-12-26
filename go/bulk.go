package indicis

import (
	"context"
	"encoding/json"
)

// BulkOptions limits the operation count and summed JSON item sizes (including
// one separator per item). Zero values select 50,000 operations and 16 MiB.
type BulkOptions struct{ Records, Bytes int }

// BulkWriter buffers ordered edits for a single caller. Each flush is atomic.
// Call Flush before closing the database. Dropping a writer discards its tail.
// After a commit error, reopen and reconcile before resuming the stream.
type BulkWriter struct {
	db         *Database
	generation uint64
	options    BulkOptions
	pending    bulkChanges
	bytes      int
	failed     error
}

// BulkWriter buffers edits against expected. PublishDirectory once before a
// large import to keep roots paged. Other writers can cause a stale generation.
func (d *Database) BulkWriter(expected uint64, opts BulkOptions) (*BulkWriter, error) {
	if opts.Records == 0 {
		opts.Records = 50000
	}
	if opts.Bytes == 0 {
		opts.Bytes = 16 << 20
	}
	if opts.Records < 1 || opts.Bytes < 1 || opts.Bytes > 63<<20 {
		return nil, ErrInvalid
	}
	return &BulkWriter{db: d, generation: expected, options: opts}, nil
}

// Generation returns the starting generation or last confirmed commit.
func (w *BulkWriter) Generation() uint64 { return w.generation }

// Each Marshal result is an owned snapshot. Keep the exact bytes used for
// admission so flushing cannot observe later mutations to nested maps or slices.
type bulkChanges struct {
	Records []json.RawMessage `json:"records,omitempty"`
	Delete  []json.RawMessage `json:"delete,omitempty"`
}

func (w *BulkWriter) appendItem(ctx context.Context, item any, insert bool) error {
	if w.failed != nil {
		return w.failed
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	data, err := json.Marshal(item)
	if err != nil {
		return ErrInvalid
	}
	n := len(data) + 1
	if n > w.options.Bytes {
		return ErrLimit
	}
	// Native commits apply deletes last. Preserve a later upsert.
	if (insert && len(w.pending.Delete) > 0) || n > w.options.Bytes-w.bytes {
		if err = w.Flush(ctx); err != nil {
			return err
		}
	}
	w.bytes += n
	if insert {
		w.pending.Records = append(w.pending.Records, data)
	} else {
		w.pending.Delete = append(w.pending.Delete, data)
	}
	return w.checkLimit(ctx)
}

func (w *BulkWriter) checkLimit(ctx context.Context) error {
	if len(w.pending.Records)+len(w.pending.Delete) >= w.options.Records || w.bytes == w.options.Bytes {
		return w.Flush(ctx)
	}
	return nil
}

// Upsert buffers a complete replacement and flushes at a limit.
func (w *BulkWriter) Upsert(ctx context.Context, r Record) error {
	return w.appendItem(ctx, r, true)
}

// Delete removes a key in stream order.
func (w *BulkWriter) Delete(ctx context.Context, k Key) error {
	return w.appendItem(ctx, k, false)
}

// Flush commits any pending edits. An empty flush leaves the generation unchanged.
func (w *BulkWriter) Flush(ctx context.Context) error {
	if w.failed != nil || w.bytes == 0 {
		return w.failed
	}
	st, err := w.db.commit(ctx, w.generation, &w.pending)
	if err != nil {
		w.failed = err
		return err
	}
	w.generation = st.Generation
	w.pending = bulkChanges{}
	w.bytes = 0
	return nil
}
