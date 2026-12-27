//go:build indicis_local

package indicis

import (
	"context"
	"fmt"
	"testing"
)

func TestBoundedPostingsResume(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	var batch Changes
	for n := 0; n < 256; n++ {
		batch.Records = append(batch.Records, Record{Namespace: "docs", ID: fmt.Sprint(n), Text: "example"})
	}
	st, err := db.Commit(ctx, 1, batch)
	if err != nil {
		t.Fatal(err)
	}
	if _, err = db.PublishPostingsBatch(ctx, st.Generation, 0); err != ErrInvalid {
		t.Fatal(err)
	}
	partial, err := db.PublishPostingsBatch(ctx, st.Generation, 1)
	if err != nil || partial.Generation != st.Generation+1 {
		t.Fatal(partial, err)
	}
	if _, err = db.PublishPostingsBatch(ctx, st.Generation, 1); err != ErrStaleGeneration {
		t.Fatal(err)
	}
	db.Close()
	w, err := OpenWriter(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	next, err := w.PublishPostingsBatch(ctx, partial.Generation, 32)
	if err != nil || next.Generation != partial.Generation+1 {
		t.Fatal(next, err)
	}
	done, err := w.PublishPostingsBatch(ctx, next.Generation, 1)
	if err != nil || done.Generation != next.Generation {
		t.Fatal(done, err)
	}
	got, _, err := w.Search(ctx, Query{Text: "example"})
	if err != nil || got.Total != 256 {
		t.Fatal(got.Total, err)
	}
}

func TestPublishWeightedPages(t *testing.T) {
	ctx := context.Background()
	c := NativeClient{Weights: map[string]any{"fields": map[string]int{"text": 1, "title": 2}}}
	db, err := c.CreateWriter(ctx, t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	st, err := db.Commit(ctx, 1, Changes{Records: []Record{{Namespace: "n", ID: "id", Text: "example"}}})
	if err != nil {
		t.Fatal(err)
	}
	next, err := db.PublishWeightedPages(ctx, st.Generation, 1)
	if err != nil || next.Generation != st.Generation+1 {
		t.Fatal(next, err)
	}
	done, err := db.PublishWeightedPages(ctx, next.Generation, 1)
	if err != nil || done.Generation != next.Generation {
		t.Fatal(done, err)
	}
}
