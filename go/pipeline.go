package indicis

import "context"

type bulkPipeline struct {
	ctx  context.Context
	done chan bulkResult
}

type bulkResult struct {
	stats DatabaseStats
	err   error
}

// PipelinedBulkWriter enables one background commit and one bounded producer
// buffer. Like BulkWriter, the returned writer is for a single caller. Each
// buffer obeys opts independently. Upsert and Delete acknowledge admission,
// not durable publication. Call Flush or Discard even on early return before
// closing the database, publishing derived data or inspecting Generation.
//
// Use a context that lives for the entire import. This context controls
// background commits. Per-call contexts control admission and synchronous
// tail writes. Cancellation never rolls back an already committed batch.
func (d *Database) PipelinedBulkWriter(ctx context.Context, expected uint64, opts BulkOptions) (*BulkWriter, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	w, err := d.BulkWriter(expected, opts)
	if err != nil {
		return nil, err
	}
	w.pipeline = &bulkPipeline{ctx: ctx}
	return w, nil
}

// Discard drops only unsubmitted edits and waits for any in-flight commit.
// An earlier publication error is returned even when the buffer is empty.
func (w *BulkWriter) Discard() error {
	w.pending = bulkChanges{}
	w.bytes = 0
	return w.wait()
}

func (w *BulkWriter) wait() error {
	if w.pipeline != nil && w.pipeline.done != nil {
		return w.confirm(<-w.pipeline.done)
	}
	return w.failed
}

func (w *BulkWriter) confirm(r bulkResult) error {
	w.pipeline.done = nil
	if r.err != nil {
		w.failed = r.err
		return r.err
	}
	w.generation = r.stats.Generation
	return nil
}

func (w *BulkWriter) submit(ctx context.Context) error {
	p := w.pipeline
	if p == nil {
		return w.Flush(ctx)
	}
	if err := w.wait(); err != nil {
		return err
	}
	if err := ctx.Err(); err != nil {
		w.failed = err
		return err
	}
	if err := p.ctx.Err(); err != nil {
		w.failed = err
		return err
	}
	pending, db, generation := w.pending, w.db, w.generation
	w.pending = bulkChanges{}
	w.bytes = 0
	done := make(chan bulkResult, 1)
	p.done = done
	go func() {
		stats, err := db.commit(p.ctx, generation, &pending)
		done <- bulkResult{stats, err}
	}()
	return nil
}
