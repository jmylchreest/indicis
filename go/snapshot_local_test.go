//go:build indicis_local

package indicis

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"testing"
)

func TestOpenSnapshot(t *testing.T) {
	ctx := context.Background()
	path := t.TempDir()
	db, err := (NativeClient{}).CreateDatabase(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	for i, text := range []string{"original", "replacement"} {
		if _, err = db.Commit(ctx, uint64(i+1), Changes{Records: []Record{{Namespace: "ns", ID: "1", Text: text}}}); err != nil {
			t.Fatal(err)
		}
	}
	db.Close()
	for _, mode := range []Residency{ResidencyFull, ResidencyLazy, ResidencyBudgeted, ResidencyAutomatic} {
		t.Run(string(mode), func(t *testing.T) {
			r, err := OpenSnapshot(ctx, path, 2, OpenOptions{Residency: mode, Budget: 1 << 20})
			if err != nil {
				t.Fatal(err)
			}
			defer r.Close()
			if g, err := r.Refresh(ctx); err != nil || g != 2 {
				t.Fatal(g, err)
			}
			hits, _, err := r.Search(ctx, Query{Text: "original"})
			if err != nil || hits.Total != 1 {
				t.Fatal(err, hits.Total)
			}
		})
	}
	if _, err := os.Stat(filepath.Join(path, "leases")); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("unexpected lease directory", err)
	}
	if _, err := OpenSnapshot(ctx, path, 0, OpenOptions{}); !errors.Is(err, ErrInvalid) {
		t.Fatal(err)
	}
	if r, err := OpenSnapshot(ctx, path, 99, OpenOptions{}); err == nil {
		r.Close()
		t.Fatal("opened missing generation")
	}
}
