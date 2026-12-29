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

func TestBulkMixedKeys(t *testing.T) {
	ctx := context.Background()
	for _, pipeline := range []bool{false, true} {
		db, err := (NativeClient{}).CreateDatabase(ctx, t.TempDir())
		if err != nil {
			t.Fatal(err)
		}
		defer db.Close()
		open := func(g uint64, o BulkOptions) *BulkWriter {
			var w *BulkWriter
			if pipeline {
				w, err = db.PipelinedBulkWriter(ctx, g, o)
			} else {
				w, err = db.BulkWriter(g, o)
			}
			if err != nil {
				t.Fatal(err)
			}
			return w
		}
		check := func(e error) {
			t.Helper()
			if e != nil {
				t.Fatal(e)
			}
		}
		w := open(1, BulkOptions{})
		a := Key{"a", "x"}
		b := Record{Namespace: "b", ID: "x", Text: "kept"}
		for i := 0; i < 8; i++ {
			check(w.Delete(ctx, a))
			check(w.Upsert(ctx, b))
		}
		if len(w.pending.Delete) != 8 || len(w.deleted) != 1 {
			t.Fatal("premature flush or duplicate keys")
		}
		check(w.Upsert(ctx, Record{Namespace: "a", ID: "x", Text: "kept"}))
		check(w.Flush(ctx))
		if w.Generation() != 3 || len(w.deleted) != 0 {
			t.Fatal(w.Generation())
		}
		res, _, e := db.Search(ctx, Query{Text: "kept", Limit: 2})
		check(e)
		if res.Total != 2 {
			t.Fatal(res)
		}
		x, _ := json.Marshal(a)
		y, _ := json.Marshal(b)
		w = open(3, BulkOptions{Bytes: len(x) + len(y) + 2})
		check(w.Delete(ctx, a))
		check(w.Upsert(ctx, b))
		if w.bytes != 0 || len(w.deleted) != 0 {
			t.Fatal("exact byte limit")
		}
		check(w.Flush(ctx))
		if w.Generation() != 4 {
			t.Fatal(w.Generation())
		}
		check(w.Delete(ctx, a))
		check(w.Discard())
		if len(w.deleted) != 0 {
			t.Fatal("discard retained keys")
		}
		w = open(1, BulkOptions{})
		check(w.Delete(ctx, a))
		check(w.Upsert(ctx, b))
		if e = w.Flush(ctx); e != ErrStaleGeneration || w.Delete(ctx, a) != e {
			t.Fatal(e)
		}
	}
}
