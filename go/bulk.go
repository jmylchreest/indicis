package indicis

import (
	"bytes"
	"context"
	"encoding/json"
	"github.com/jmylchreest/indicis/go/internal/native"
	"strings"
)

// BulkOptions limits the operation count and summed metadata and binary entry sizes (including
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
	deleted    map[Key]struct{}
	bytes      int
	failed     error
	pipeline   *bulkPipeline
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
// With pipelining it can lag the store until Flush or Discard returns.
func (w *BulkWriter) Generation() uint64 { return w.generation }

// Each Marshal result is an owned snapshot. Keep the exact bytes used for
// admission so flushing cannot observe later mutations to nested maps or slices.
type bulkChanges struct {
	blobs   []native.BlobRow
	Records []json.RawMessage `json:"records,omitempty"`
	Delete  []json.RawMessage `json:"delete,omitempty"`
}

func (w *BulkWriter) appendItem(ctx context.Context, item any, key Key, insert bool) error {
	if w.failed != nil {
		return w.failed
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	if p := w.pipeline; p != nil {
		if err := p.ctx.Err(); err != nil {
			return err
		}
		if p.done != nil {
			select {
			case result := <-p.done:
				if err := w.confirm(result); err != nil {
					return err
				}
			default:
			}
		}
	}
	var fields Blobs
	if row, ok := item.(Record); ok && len(row.Blobs) > 0 {
		fields = row.Blobs
		row.Blobs = nil
		item = row
	}
	size, err := fields.Size()
	if err != nil {
		return err
	}
	data, err := json.Marshal(item)
	if err != nil {
		return ErrInvalid
	}
	n := len(data) + 1 + size
	if n > w.options.Bytes {
		return ErrLimit
	}
	// Native commits apply deletes last. Preserve a later upsert.
	_, conflict := w.deleted[key]
	if (insert && conflict) || n > w.options.Bytes-w.bytes {
		if err = w.submit(ctx); err != nil {
			return err
		}
	}
	previous := w.pending
	w.bytes += n
	if insert {
		if len(fields) > 0 {
			owned := make(Blobs, len(fields))
			for name, v := range fields {
				owned[strings.Clone(name)] = bytes.Clone(v)
			}
			w.pending.blobs = append(w.pending.blobs, native.BlobRow{Index: len(w.pending.Records), Fields: owned})
		}
		w.pending.Records = append(w.pending.Records, data)
	} else {
		w.pending.Delete = append(w.pending.Delete, data)
	}
	if err := w.checkLimit(ctx); err != nil {
		// Backpressure can outlast the caller. A rejected edit must not be
		// published by a subsequent Flush with a fresh context.
		if w.pipeline != nil {
			if insert {
				w.pending.Records[len(previous.Records)] = nil
				clear(w.pending.blobs[len(previous.blobs):])
			} else {
				w.pending.Delete[len(previous.Delete)] = nil
			}
			w.pending = previous
			w.bytes -= n
		}
		return err
	}
	// Only index admitted deletes still in the producer buffer. A limit
	// can submit the whole batch or cancel admission during backpressure.
	if !insert && w.bytes != 0 {
		if w.deleted == nil {
			w.deleted = make(map[Key]struct{})
		}
		// Small substrings must not retain the producer's input buffer.
		w.deleted[Key{Namespace: strings.Clone(key.Namespace), ID: strings.Clone(key.ID)}] = struct{}{}
	}
	return nil
}

func (w *BulkWriter) resetPending() {
	w.pending = bulkChanges{}
	w.deleted = nil
	w.bytes = 0
}

func (w *BulkWriter) checkLimit(ctx context.Context) error {
	if len(w.pending.Records)+len(w.pending.Delete) >= w.options.Records || w.bytes == w.options.Bytes {
		return w.submit(ctx)
	}
	return nil
}

// Upsert buffers a complete replacement and flushes at a limit.
func (w *BulkWriter) Upsert(ctx context.Context, r Record) error {
	if !r.validText() {
		return ErrInvalid
	}
	return w.appendItem(ctx, r, Key{Namespace: r.Namespace, ID: r.ID}, true)
}

// Delete removes a key in stream order.
func (w *BulkWriter) Delete(ctx context.Context, k Key) error {
	if !k.validText() {
		return ErrInvalid
	}
	return w.appendItem(ctx, k, k, false)
}

// Flush waits for the previous commit and synchronously commits the tail.
// A cancelled caller still waits for the previous commit outcome. Failure
// of a commit is sticky. Reopen and reconcile before retrying.
func (w *BulkWriter) Flush(ctx context.Context) error {
	if err := w.wait(); err != nil || w.bytes == 0 {
		return err
	}
	if w.pipeline != nil {
		if err := w.pipeline.ctx.Err(); err != nil {
			return err
		}
	}
	st, err := w.db.commit(ctx, w.generation, &w.pending)
	if err != nil {
		w.failed = err
		return err
	}
	w.generation = st.Generation
	w.resetPending()
	return nil
}
