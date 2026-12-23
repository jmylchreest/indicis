package indicis

import (
	"context"
	"reflect"
	"testing"
)

func TestPagedReader(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	d, err := (NativeClient{}).CreateDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer d.Close()
	rows := []Record{{Namespace: "a", ID: "1", Text: "alpha", Vectors: map[string][]float32{"v": {1}}}, {Namespace: "a", ID: "2", Text: "alpha", Vectors: map[string][]float32{"v": {2}}}}
	if _, err = d.Commit(ctx, 1, Changes{Records: rows}); err != nil {
		t.Fatal(err)
	}
	qs := []Query{{Text: "alpha"}, {Vector: &Vector{Field: "v", Metric: "dot", Values: []float32{1}}}}
	var expected []Result
	for _, q := range qs {
		r, _, err := d.Search(ctx, q)
		if err != nil {
			t.Fatal(err)
		}
		expected = append(expected, r)
	}
	d.Close()
	pool := NewMemoryBudget(1 << 20)
	p, err := OpenPagedDatabase(ctx, dir, PageOptions{Cache: 1 << 20, Workspace: 4096, Shared: pool})
	if err != nil {
		t.Fatal(err)
	}
	defer p.Close()
	if stats, err := p.CacheStats(ctx); err != nil || stats.Decoded != 0 {
		t.Fatal(stats, err)
	}
	for i, q := range qs {
		got, s, err := p.Search(ctx, q)
		if err != nil || s.Generation != 2 || !reflect.DeepEqual(got, expected[i]) {
			t.Fatalf("got %+v want %+v stats %+v err %v", got, expected[i], s, err)
		}
	}
	stats, err := p.CacheStats(ctx)
	if err != nil || stats.Used == 0 || stats.Hits == 0 {
		t.Fatal(stats, err)
	}
	if u, err := pool.Usage(); err != nil || u.Primary != stats.Used {
		t.Fatal(u, err)
	}
	if s, err := p.TrimCache(ctx); err != nil || s.Used != 0 || s.Evictions == 0 {
		t.Fatal(s, err)
	}
	if n, err := pool.Used(); err != nil || n != 0 {
		t.Fatal(n, err)
	}
	if _, _, err = p.Search(ctx, Query{Text: "alpha", Syntax: true}); err != ErrUnavailable {
		t.Fatal(err)
	}
	stopped, cancel := context.WithCancel(ctx)
	cancel()
	if _, _, err = p.Search(stopped, qs[0]); err != context.Canceled {
		t.Fatal(err)
	}
	p.Revoke()
	if _, _, err = p.Search(ctx, qs[0]); err != ErrRevoked {
		t.Fatal(err)
	}
	p.Close()
	tiny, err := OpenPagedDatabase(ctx, dir, PageOptions{Workspace: 1})
	if err != nil {
		t.Fatal(err)
	}
	defer tiny.Close()
	if _, _, err = tiny.Search(ctx, qs[0]); err != ErrLimit {
		t.Fatal(err)
	}
}

func TestPagedProjectionWithoutRetention(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	c := NativeClient{Weights: map[string]any{"policy": map[string]any{"text": map[string]any{"kind": "text", "project": true}}}}
	d, err := c.CreateDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer d.Close()
	if _, err = d.Commit(ctx, 1, Changes{Records: []Record{{Namespace: "docs", ID: "1", Text: "alpha"}}}); err != nil {
		t.Fatal(err)
	}
	q := Query{Text: "alpha", Select: []string{"text"}}
	want, _, err := d.Search(ctx, q)
	if err != nil {
		t.Fatal(err)
	}
	d.Close()
	p, err := OpenPagedDatabase(ctx, dir, PageOptions{Cache: 4096, Workspace: 4096, Shared: NewMemoryBudget(0)})
	if err != nil {
		t.Fatal(err)
	}
	defer p.Close()
	got, _, err := p.Search(ctx, q)
	if err != nil || got.Total != 1 || !reflect.DeepEqual(got, want) {
		t.Fatal(got, want, err)
	}
	if s, err := p.CacheStats(ctx); err != nil || s.Used != 0 || s.Bypasses < 2 {
		t.Fatal(s, err)
	}
}
