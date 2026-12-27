package indicis

import (
	"context"
	"errors"
	"testing"
	"time"
)

func TestUnifiedOpenResidencyModes(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	d, err := (NativeClient{}).CreateDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	if _, err = d.Commit(ctx, 1, Changes{Records: []Record{
		{Namespace: "docs", ID: "1", Text: "needle alpha"},
		{Namespace: "docs", ID: "2", Text: "haystack beta"},
	}}); err != nil {
		d.Close()
		t.Fatal(err)
	}
	d.Close()

	pool := NewMemoryBudget(8 << 20)
	for _, tc := range []struct {
		want Residency
		opts OpenOptions
	}{
		{ResidencyLazy, OpenOptions{Residency: ResidencyLazy, Shared: pool}},
		{ResidencyBudgeted, OpenOptions{Residency: ResidencyBudgeted, Budget: 1 << 20, Shared: pool}},
		{ResidencyFull, OpenOptions{Residency: ResidencyFull, Engines: AllResidentEngines(), Prepare: true, Budget: 4 << 20, Shared: pool}},
		{ResidencyLazy, OpenOptions{Residency: ResidencyAutomatic, Budget: 0, Shared: pool}},
		{ResidencyBudgeted, OpenOptions{Residency: ResidencyAutomatic, Budget: 1, Shared: pool}},
		{ResidencyBudgeted, OpenOptions{Residency: ResidencyAutomatic, Budget: 4 << 20, Engines: []Engine{Trigram}, Shared: pool}},
	} {
		r, err := Open(ctx, dir, tc.opts)
		if err != nil {
			t.Fatalf("Open(%+v): %v", tc.opts, err)
		}
		if r.Residency() != tc.want {
			r.Close()
			t.Fatalf("Residency() = %q, want %q", r.Residency(), tc.want)
		}
		if gen, err := r.Generation(ctx); err != nil || gen != 2 {
			r.Close()
			t.Fatalf("Generation(%+v): gen=%d err=%v", tc.opts, gen, err)
		}
		res, _, err := r.Search(ctx, Query{Text: "needle"})
		if err != nil || res.Total != 1 {
			r.Close()
			t.Fatalf("Search(%+v): res=%+v err=%v", tc.opts, res, err)
		}
		if err := r.Trim(ctx); err != nil {
			r.Close()
			t.Fatalf("Trim(%+v): %v", tc.opts, err)
		}
		if gen, err := r.Refresh(ctx); err != nil || gen != 2 {
			r.Close()
			t.Fatalf("Refresh(%+v): gen=%d err=%v", tc.opts, gen, err)
		}
		r.Close()
	}
	used, err := pool.Used()
	if err != nil || used != 0 {
		t.Fatalf("expected pool released to 0, got used=%d err=%v", used, err)
	}

	// Verify Revoke wakes a waiter blocked on the gate immediately.
	r, err := Open(ctx, dir, OpenOptions{Residency: ResidencyBudgeted, Budget: 1 << 20})
	if err != nil {
		t.Fatal(err)
	}
	r.gate <- struct{}{}
	errCh := make(chan error, 1)
	go func() {
		errCh <- r.Trim(ctx)
	}()
	time.Sleep(15 * time.Millisecond)
	r.Revoke()
	if err := <-errCh; !errors.Is(err, ErrRevoked) {
		<-r.gate
		r.Close()
		t.Fatalf("expected ErrRevoked on revoked waiter, got %v", err)
	}
	<-r.gate
	r.Close()
}
