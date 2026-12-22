package indicis

import (
	"context"
	"errors"
	"testing"
)

func TestOnlineMaintenance(t *testing.T) {
	ctx := context.Background()
	d, err := (NativeClient{}).CreateDatabase(ctx, t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer d.Close()
	first, err := d.Commit(ctx, 1, Changes{Records: symbolRows(500)})
	if err != nil {
		t.Fatal(err)
	}
	b := CompactionBudget{Buckets: 2, Bytes: 1 << 20, Force: true}
	tiny, err := d.Plan(ctx, CompactionBudget{Buckets: 1, Bytes: 1, Force: true})
	if err != nil || tiny.Buckets != 0 {
		t.Fatal(tiny, err)
	}
	plan, err := d.Plan(ctx, b)
	if err != nil || plan.Buckets != 2 || plan.InputBytes == 0 || plan.Generation != first.Generation {
		t.Fatal(plan, err)
	}
	pinned, err := d.Pin(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer pinned.Close()
	q := Query{Text: "HTTPClient"}
	paused, resume := make(chan struct{}), make(chan struct{})
	done := make(chan error, 1)
	go func() {
		_, err := d.Prepare(ctx, 2, b, func(p MaintenanceStats) {
			if p.Completed == 1 {
				close(paused)
				<-resume
			}
		})
		done <- err
	}()
	select {
	case <-paused:
	case err := <-done:
		t.Fatalf("no progress %v", err)
	}
	got, _, readErr := d.Search(ctx, q)
	_, writeErr := d.Commit(ctx, 2, Changes{Delete: []Key{{"symbols", "1"}}})
	close(resume)
	if err = <-done; err != ErrStaleGeneration || readErr != nil || writeErr != nil || got.Total != 500 {
		t.Fatal(err, readErr, writeErr, got.Total)
	}
	cancelled, cancel := context.WithCancel(ctx)
	defer cancel()
	if _, err = d.Prepare(cancelled, 3, b, func(MaintenanceStats) { cancel() }); err != context.Canceled {
		t.Fatal(err)
	}
	stage, err := d.Prepare(ctx, 3, b, nil)
	if err != nil || stage.Completed != 2 {
		t.Fatal(stage, err)
	}
	if _, err = d.PublishCompaction(ctx, stage.Ticket); err != nil {
		t.Fatal(err)
	}
	if got, s, e := d.Search(ctx, q); e != nil || s.Generation != 4 || got.Total != 499 {
		t.Fatal(e, s, got.Total)
	}
	if got, s, e := pinned.Search(ctx, q); e != nil || s.Generation != 2 || got.Total != 500 {
		t.Fatal(e, s, got.Total)
	}
	preview, err := d.Collect(ctx, 4, 1, false)
	if err != nil || preview.Objects == 0 {
		t.Fatal(preview, err)
	}
	if _, err = d.Collect(ctx, 4, 1, true); !errors.Is(err, ErrBusy) {
		t.Fatal(err)
	}
	pinned.Close()
	if s, e := d.Collect(ctx, 4, 1, true); e != nil || s.Objects != preview.Objects {
		t.Fatal(s, e)
	}
	stale, err := d.Prepare(ctx, 4, b, nil)
	if err != nil {
		t.Fatal(err)
	}
	if _, err = d.Commit(ctx, 4, Changes{}); err != nil {
		t.Fatal(err)
	}
	if _, err = d.PublishCompaction(ctx, stale.Ticket); err != ErrStaleGeneration {
		t.Fatal(err)
	}
	if result, e := d.Compact(ctx, b); e != nil || result.Generation != 6 {
		t.Fatal(result, e)
	}
	p, err := d.Pin(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer p.Close()
	d.Revoke()
	if _, _, err = p.Search(ctx, q); err != ErrRevoked {
		t.Fatal(err)
	}
	if _, _, err = d.Search(ctx, q); err != ErrRevoked {
		t.Fatal(err)
	}
}

func TestConditionalCompaction(t *testing.T) {
	ctx := context.Background()
	d, err := (NativeClient{}).CreateDatabase(ctx, t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer d.Close()
	b := CompactionBudget{Buckets: 4, Bytes: 8 << 20}
	first, err := d.Commit(ctx, 1, Changes{Records: symbolRows(500)})
	if err != nil {
		t.Fatal(err)
	}
	skip, err := d.CompactIfNeeded(ctx, b, 0)
	if err != nil || skip.Generation != first.Generation || skip.Completed != 0 {
		t.Fatal(skip, err)
	}
	// A forced plan offers real work even on a packed store, with zero
	// estimated savings. Exercise both sides of the inclusive threshold.
	b.Force = true
	plan, err := d.Plan(ctx, b)
	if err != nil || plan.Buckets == 0 {
		t.Fatal(plan, err)
	}
	skip, err = d.CompactIfNeeded(ctx, b, plan.ReclaimableBytes+1)
	if err != nil || skip.Generation != first.Generation || skip.Completed != 0 || skip.WrittenBytes != 0 {
		t.Fatal(skip, err)
	}
	job, err := d.CompactIfNeeded(ctx, b, plan.ReclaimableBytes)
	if err != nil || job.Generation != first.Generation+1 || job.Completed != plan.Buckets {
		t.Fatal(job, err)
	}
}
