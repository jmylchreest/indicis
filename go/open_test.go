package indicis

import (
	"context"
	"errors"
	"testing"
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

	for _, tc := range []struct {
		want   Residency
		opts   OpenOptions
		wantOK bool
	}{
		{ResidencyLazy, OpenOptions{Residency: ResidencyLazy}, true},
		{ResidencyBudgeted, OpenOptions{Residency: ResidencyBudgeted, Budget: 1 << 20}, true},
		{ResidencyFull, OpenOptions{Residency: ResidencyFull}, true},
		{ResidencyLazy, OpenOptions{Residency: ResidencyAutomatic, Budget: 0}, true},
		{ResidencyBudgeted, OpenOptions{Residency: ResidencyAutomatic, Budget: 1 << 20}, true},
		{"", OpenOptions{Residency: ResidencyFull, Engines: []Engine{Trigram}}, false},
		{"", OpenOptions{Residency: ResidencyFull, Budget: 1 << 20}, false},
	} {
		r, err := Open(ctx, dir, tc.opts)
		if !tc.wantOK {
			if !errors.Is(err, ErrUnavailable) {
				t.Fatalf("expected ErrUnavailable for %+v, got %v", tc.opts, err)
			}
			continue
		}
		if err != nil {
			t.Fatalf("Open(%+v): %v", tc.opts, err)
		}
		if r.Residency() != tc.want {
			r.Close()
			t.Fatalf("Residency() = %q, want %q", r.Residency(), tc.want)
		}
		res, _, err := r.Search(ctx, Query{Text: "needle"})
		if err != nil || res.Total != 1 {
			r.Close()
			t.Fatalf("Search(%+v): res=%+v err=%v", tc.opts, res, err)
		}
		if gen, err := r.Refresh(ctx); err != nil || gen != 2 {
			r.Close()
			t.Fatalf("Refresh(%+v): gen=%d err=%v", tc.opts, gen, err)
		}
		r.Close()
	}
}
