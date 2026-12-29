package indicis

import (
	"context"
	"errors"
	"testing"
)

func TestPipelinedBulkReopen(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	w, err := db.PipelinedBulkWriter(ctx, 1, BulkOptions{Records: 2})
	if err != nil {
		t.Fatal(err)
	}
	r := Record{Namespace: "n", ID: "one", Text: "old"}
	if err = w.Upsert(ctx, r); err != nil {
		t.Fatal(err)
	}
	if err = w.Delete(ctx, Key{"n", "one"}); err != nil {
		t.Fatal(err)
	}
	r.Text = "replacement"
	if err = w.Upsert(ctx, r); err != nil {
		t.Fatal(err)
	}
	if err = w.Flush(ctx); err != nil || w.Generation() != 3 {
		t.Fatal(err, w.Generation())
	}
	if err = w.Flush(ctx); err != nil || w.Generation() != 3 {
		t.Fatal(err, w.Generation())
	}
	db.Close()
	reopened, err := OpenDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer reopened.Close()
	got, _, err := reopened.Search(ctx, Query{Text: "replacement"})
	if err != nil || got.Total != 1 {
		t.Fatal(err, got.Total)
	}
}

func TestPipelinedFailureStopsTail(t *testing.T) {
	ctx := context.Background()
	db, err := (NativeClient{}).CreateWriter(ctx, t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	w, err := db.PipelinedBulkWriter(ctx, 99, BulkOptions{Records: 1})
	if err != nil {
		t.Fatal(err)
	}
	if err = w.Upsert(ctx, Record{Namespace: "n", ID: "x", Text: "x"}); err != nil {
		t.Fatal(err)
	}
	if err = w.Flush(ctx); err != ErrStaleGeneration || w.Discard() != err || w.Flush(ctx) != err {
		t.Fatal(err)
	}
	st, err := db.Stats(ctx)
	if err != nil || st.Generation != 1 {
		t.Fatal(err, st)
	}
}

func TestPipelinedCancellationAndDiscard(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	db, err := (NativeClient{}).CreateWriter(ctx, t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	w, err := db.PipelinedBulkWriter(ctx, 1, BulkOptions{Records: 2})
	if err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{"one", "two", "discard"} {
		if err = w.Upsert(ctx, Record{Namespace: "n", ID: id, Text: "value"}); err != nil {
			t.Fatal(err)
		}
	}
	if err = w.Discard(); err != nil || w.Generation() != 2 {
		t.Fatal(err, w.Generation())
	}
	if err = w.Upsert(ctx, Record{Namespace: "n", ID: "stop", Text: "value"}); err != nil {
		t.Fatal(err)
	}
	cancel()
	if err = w.Flush(context.Background()); !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
	if err = w.Discard(); err != nil {
		t.Fatal(err)
	}
	got, _, err := db.Search(context.Background(), Query{Text: "value"})
	if err != nil || got.Total != 2 {
		t.Fatal(err, got.Total)
	}
}

func TestPipelineBackpressureAndFailure(t *testing.T) {
	ctx := context.Background()
	db, err := (NativeClient{}).CreateWriter(ctx, t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	w, err := db.PipelinedBulkWriter(ctx, 1, BulkOptions{Records: 2})
	if err != nil {
		t.Fatal(err)
	}
	// Hold the database writer lock until one batch is dispatched and
	// a second batch has started buffering. No publication can complete.
	func() {
		db.state.writer.Lock()
		defer db.state.writer.Unlock()
		for _, id := range []string{"one", "two", "three"} {
			if err := w.Upsert(ctx, Record{Namespace: "n", ID: id, Text: "value"}); err != nil {
				t.Fatal(err)
			}
		}
		if w.pipeline.done == nil || len(w.pending.Records) != 1 || w.Generation() != 1 {
			t.Fatal("expected one active batch and one pending edit")
		}
		db.Revoke()
	}()
	if err = w.Flush(ctx); !errors.Is(err, ErrRevoked) || w.Discard() != err || w.Generation() != 1 {
		t.Fatal(err, w.Generation())
	}
}

type cancelDuringEncoding struct{ cancel context.CancelFunc }

func (item cancelDuringEncoding) MarshalJSON() ([]byte, error) {
	item.cancel()
	return []byte(`{"namespace":"n","id":"rejected","text":"value"}`), nil
}

func TestCancelledAdmissionDoesNotReachFlush(t *testing.T) {
	ctx := context.Background()
	db, err := (NativeClient{}).CreateWriter(ctx, t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	w, err := db.PipelinedBulkWriter(ctx, 1, BulkOptions{Records: 2})
	if err != nil {
		t.Fatal(err)
	}
	if err := w.Upsert(ctx, Record{Namespace: "n", ID: "accepted", Text: "value"}); err != nil {
		t.Fatal(err)
	}
	size := w.bytes
	call, cancel := context.WithCancel(ctx)
	defer cancel()
	if err := w.appendItem(call, cancelDuringEncoding{cancel}, Key{"n", "rejected"}, true); !errors.Is(err, context.Canceled) || w.bytes != size {
		t.Fatal(err, w.bytes, size)
	}
	if err := w.Flush(ctx); err != nil {
		t.Fatal(err)
	}
	got, _, err := db.Search(ctx, Query{Text: "value"})
	if err != nil || got.Total != 1 {
		t.Fatal(err, got.Total)
	}
}

func TestCancelledBulkDeleteLeavesNoBoundary(t *testing.T) {
	ctx := context.Background()
	w, err := (*Database)(nil).PipelinedBulkWriter(ctx, 1, BulkOptions{Records: 2})
	if err != nil {
		t.Fatal(err)
	}
	if err = w.Delete(ctx, Key{"n", "first"}); err != nil {
		t.Fatal(err)
	}
	call, cancel := context.WithCancel(ctx)
	defer cancel()
	rejected := Key{"n", "rejected"}
	err = w.appendItem(call, cancelDuringEncoding{cancel}, rejected, false)
	if !errors.Is(err, context.Canceled) || len(w.deleted) != 1 || len(w.pending.Delete) != 1 {
		t.Fatal(err, w.deleted)
	}
	if _, ok := w.deleted[rejected]; ok {
		t.Fatal("retained rejected key")
	}
}
