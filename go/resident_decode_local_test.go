//go:build indicis_local

package indicis

import (
	"context"
	"errors"
	"testing"
)

func TestResidentDecodedAllowance(t *testing.T) {
	ctx := context.Background()
	path := t.TempDir()
	db, e := (NativeClient{}).CreateDatabase(ctx, path)
	if e != nil {
		t.Fatal(e)
	}
	_, e = db.Commit(ctx, 1, Changes{Records: []Record{{Namespace: "scope", ID: "id", Text: "needle"}}})
	db.Close()
	if e != nil {
		t.Fatal(e)
	}
	for _, generation := range []uint64{0, 2} {
		for _, limit := range []uint64{1, 4096, 0} {
			r, e := openCollection(ctx, path, OpenOptions{Residency: ResidencyFull, ReadOnly: true, ResidentDecodedBytes: limit}, generation)
			if limit == 1 {
				if !errors.Is(e, ErrLimit) {
					t.Fatalf("generation %d expected limit, got %v", generation, e)
				}
				continue
			}
			if e != nil {
				t.Fatal(e)
			}
			r.Close()
		}
	}
}
