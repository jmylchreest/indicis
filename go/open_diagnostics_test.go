//go:build indicis_local

package indicis

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"testing"
)

func TestCollectionSearchDiagnostics(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	db, err := (NativeClient{}).CreateDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	if _, err = db.Commit(ctx, 1, Changes{Records: []Record{{Namespace: "n", ID: "i", Text: "needle"}}}); err != nil {
		t.Fatal(err)
	}
	if _, err = db.PublishPostings(ctx, 2); err != nil {
		t.Fatal(err)
	}
	db.Close()
	for _, mode := range []Residency{ResidencyBudgeted, ResidencyFull} {
		t.Run(string(mode), func(t *testing.T) {
			r, err := Open(ctx, dir, OpenOptions{Residency: mode, Budget: 4 << 20, Workspace: 1 << 20})
			if err != nil {
				t.Fatal(err)
			}
			defer r.Close()
			q := Query{Text: "needle", Limit: 1}
			result, d, err := r.SearchWithDiagnostics(ctx, q)
			if err != nil || len(result.Hits) != 1 || d.Residency != mode {
				t.Fatalf("%+v %+v %v", result, d, err)
			}
			if mode == ResidencyBudgeted && (d.Paged == nil || d.Paged.Used != 1 || d.Paged.BlocksVisited != 1) {
				t.Fatalf("unexpected paged counters %+v", d.Paged)
			}
			if mode == ResidencyFull && d.Resident == nil {
				t.Fatal("missing resident diagnostics")
			}
			stopped, cancel := context.WithCancel(ctx)
			cancel()
			if _, _, err = r.SearchWithDiagnostics(stopped, q); !errors.Is(err, context.Canceled) {
				t.Fatalf("cancellation: %v", err)
			}
		})
	}
}

func TestWeightedCompressedPages(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	if err := ConfigureBlockRows(ctx, dir, 16); err != nil {
		t.Fatal(err)
	}
	client := NativeClient{Weights: map[string]any{"fields": map[string]int{"text": 1, "title": 2}}}
	db, err := client.CreateWriter(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	rows := make([]Record, 4096)
	for j := range rows {
		title := strings.Repeat("x", 512)
		if j == 555 {
			title = "needle"
		}
		rows[j] = Record{Namespace: "docs", ID: fmt.Sprintf("%04d", j), Text: "common", Fields: map[string]string{"title": title}}
	}
	if _, err = db.Commit(ctx, 1, Changes{Records: rows}); err != nil {
		t.Fatal(err)
	}
	if _, err = db.PublishPostings(ctx, 2); err != nil {
		t.Fatal(err)
	}
	db.Close()
	r, err := Open(ctx, dir, OpenOptions{Residency: ResidencyBudgeted, Budget: 4 << 20, Workspace: 4 << 20, ReadOnly: true})
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	for n := 0; n < 3; n++ {
		result, d, err := r.SearchWithDiagnostics(ctx, Query{Text: "needle", Limit: 1})
		if err != nil || len(result.Hits) != 1 || result.Hits[0].ID != "0555" || d.Paged == nil || d.Paged.Decoded >= 16<<10 || (n > 0 && d.Paged.Decoded != 0) {
			t.Fatalf("round %d: %+v %+v %v", n, result, d.Paged, err)
		}
	}
}
