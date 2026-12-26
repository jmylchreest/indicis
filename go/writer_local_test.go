//go:build indicis_local

package indicis

import (
	"context"
	"testing"
)

func TestDeferredRefreshReuse(t *testing.T) {
	ctx := context.Background()
	d, err := (NativeClient{}).CreateWriter(ctx, t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer d.Close()
	if _, err = d.Commit(ctx, 1, Changes{Records: []Record{{Namespace: "n", ID: "1", Text: "fresh"}}}); err != nil {
		t.Fatal(err)
	}
	for _, want := range []int{0, 1} {
		if stats, err := d.Refresh(ctx); err != nil || stats.ChunksReused != want {
			t.Fatalf("want %d reused chunks, got %+v, %v", want, stats, err)
		}
	}
}
