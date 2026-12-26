package indicis

import (
	"bytes"
	"context"
	"encoding/json"
	"testing"
)

func TestBulkOrdering(t *testing.T) {
	ctx := context.Background()
	d, err := (NativeClient{}).CreateDatabase(ctx, t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer d.Close()
	w, err := d.BulkWriter(1, BulkOptions{Records: 3})
	if err != nil {
		t.Fatal(err)
	}
	r := Record{Namespace: "a", ID: "1", Text: "item", Fields: map[string]string{"doc": "old"}}
	if err = w.Upsert(ctx, r); err != nil {
		t.Fatal(err)
	}
	r.Fields["doc"] = "changed"
	var snapshot Record
	if json.Unmarshal(w.pending.Records[0], &snapshot) != nil || snapshot.Fields["doc"] != "old" {
		t.Fatal("aliased fields")
	}
	if err = w.Delete(ctx, Key{"a", "1"}); err != nil {
		t.Fatal(err)
	}
	if err = w.Upsert(ctx, r); err != nil || w.Generation() != 2 {
		t.Fatal(err)
	}
	if err = w.Flush(ctx); err != nil || w.Generation() != 3 {
		t.Fatal(err)
	}
	if err = w.Flush(ctx); err != nil || w.Generation() != 3 {
		t.Fatal(err)
	}
	got, _, err := d.Search(ctx, Query{Text: "item"})
	if err != nil || len(got.Hits) != 1 {
		t.Fatal(got, err)
	}
	for i := 0; i < 3; i++ {
		if err = w.Upsert(ctx, r); err != nil {
			t.Fatal(err)
		}
	}
	if w.Generation() != 4 {
		t.Fatal(w.Generation())
	}
	small, _ := d.BulkWriter(4, BulkOptions{Bytes: 1})
	if err = small.Upsert(ctx, r); err != ErrLimit {
		t.Fatal(err)
	}
	stale, _ := d.BulkWriter(1, BulkOptions{Records: 1})
	if err = stale.Upsert(ctx, r); err != ErrStaleGeneration || stale.Flush(ctx) != err {
		t.Fatal(err)
	}
}

func TestBulkWireSnapshot(t *testing.T) {
	ctx := context.Background()
	r := Record{Namespace: "scope", ID: "id", Text: "<abc> & ሀ", Tags: map[string][]string{"labels": {"first"}}, Vectors: map[string][]float32{"v": {1, 2}}, Numbers: map[string]int64{"n": 42}}
	k := Key{"scope", "other"}
	want, err := json.Marshal(Changes{Records: []Record{r}, Delete: []Key{k}})
	if err != nil {
		t.Fatal(err)
	}
	w, err := (*Database)(nil).BulkWriter(1, BulkOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if err = w.Upsert(ctx, r); err != nil {
		t.Fatal(err)
	}
	if err = w.Delete(ctx, k); err != nil {
		t.Fatal(err)
	}
	r.Tags["labels"][0] = "later"
	r.Vectors["v"][0] = 5
	r.Numbers["n"] = 7
	got, err := json.Marshal(w.pending)
	if err != nil || !bytes.Equal(got, want) {
		t.Fatalf("snapshot %s want %s (%v)", got, want, err)
	}
	if w.bytes != len(w.pending.Records[0])+len(w.pending.Delete[0])+2 {
		t.Fatal("incorrect byte accounting")
	}
}
