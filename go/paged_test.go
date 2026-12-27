package indicis

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"sync"
	"testing"
	"time"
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
	if _, _, err = p.Search(ctx, Query{Text: "alpha", Explain: true}); err != nil && err != ErrUnavailable {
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

func TestPagedConcurrentCancellationAndTrim(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	d, err := (NativeClient{}).CreateDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	rows := make([]Record, 8000)
	for i := range rows {
		rows[i] = Record{Namespace: "docs", ID: fmt.Sprint(i), Text: fmt.Sprintf("alpha %d", i%17)}
	}
	if _, err = d.Commit(ctx, 1, Changes{Records: rows}); err != nil {
		d.Close()
		t.Fatal(err)
	}
	d.Close()

	pool := NewMemoryBudget(8 << 20)
	p, err := OpenPagedDatabase(ctx, dir, PageOptions{Cache: 8 << 20, Workspace: 4 << 20, Shared: pool})
	if err != nil {
		t.Fatal(err)
	}
	defer p.Close()

	// Warm the cache so we can assert a cancelled TrimCache leaves retained bytes intact.
	if res, _, err := p.Search(ctx, Query{Text: "alpha", Limit: 5}); err != nil || res.Total != len(rows) {
		t.Fatalf("warm search failed: total=%d err=%v", res.Total, err)
	}
	before, err := p.CacheStats(ctx)
	if err != nil || before.Used == 0 {
		t.Fatalf("expected warm cache, got %+v err=%v", before, err)
	}

	// Hold the Go gate directly to verify waiters return promptly on cancel/revoke
	// without entering Rust or triggering a trim.
	p.gate <- struct{}{}
	cancelCtx, cancel := context.WithTimeout(ctx, 20*time.Millisecond)
	defer cancel()
	start := time.Now()
	if _, err := p.TrimCache(cancelCtx); !errors.Is(err, context.DeadlineExceeded) {
		<-p.gate
		t.Fatalf("expected deadline exceeded on blocked TrimCache, got %v", err)
	}
	if _, _, err := p.Search(cancelCtx, Query{Text: "alpha", Limit: 1}); !errors.Is(err, context.DeadlineExceeded) {
		<-p.gate
		t.Fatalf("expected deadline exceeded on blocked Search, got %v", err)
	}
	if elapsed := time.Since(start); elapsed > time.Second {
		<-p.gate
		t.Fatalf("blocked waiters took too long: %v", elapsed)
	}
	<-p.gate

	after, err := p.CacheStats(ctx)
	if err != nil || after.Used != before.Used || after.Evictions != before.Evictions {
		t.Fatalf("cancelled TrimCache modified cache: before=%+v after=%+v err=%v", before, after, err)
	}

	// Exercise concurrent Search, CacheStats, cancelled TrimCache and Close under -race.
	var wg sync.WaitGroup
	for range 4 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for range 5 {
				c, stop := context.WithTimeout(ctx, 25*time.Millisecond)
				_, _, _ = p.Search(c, Query{Text: "alpha", Limit: 5})
				stop()
			}
		}()
	}
	for range 2 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for range 5 {
				c, stop := context.WithTimeout(ctx, 10*time.Millisecond)
				_, _ = p.CacheStats(c)
				_, _ = p.TrimCache(c)
				stop()
			}
		}()
	}
	wg.Wait()

	// Verify Revoke wakes a waiter blocked on the gate immediately.
	p.gate <- struct{}{}
	errCh := make(chan error, 1)
	go func() {
		_, err := p.TrimCache(ctx)
		errCh <- err
	}()
	time.Sleep(15 * time.Millisecond)
	p.Revoke()
	if err := <-errCh; !errors.Is(err, ErrRevoked) {
		<-p.gate
		t.Fatalf("expected ErrRevoked on revoked waiter, got %v", err)
	}
	<-p.gate
	p.Close()
	if _, err := p.CacheStats(ctx); !errors.Is(err, ErrRevoked) && !errors.Is(err, ErrClosed) {
		t.Fatalf("expected ErrRevoked or ErrClosed after revoke+close, got %v", err)
	}
}

func TestPagedPublishDirectory(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	d, err := (NativeClient{}).CreateDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	rows := []Record{
		{Namespace: "docs", ID: "1", Text: "alpha parser"},
		{Namespace: "docs", ID: "2", Text: "beta runtime"},
	}
	if _, err = d.Commit(ctx, 1, Changes{Records: rows}); err != nil {
		d.Close()
		t.Fatal(err)
	}
	stats, err := d.PublishDirectory(ctx, 2)
	if err != nil || stats.Generation != 3 {
		d.Close()
		t.Fatalf("PublishDirectory failed: stats=%+v err=%v", stats, err)
	}
	want, _, err := d.Search(ctx, Query{Text: "alpha", Syntax: true})
	if err != nil {
		d.Close()
		t.Fatal(err)
	}
	if _, err = d.Commit(ctx, 3, Changes{Records: []Record{{Namespace: "docs", ID: "3", Text: "alpha fresh"}}}); err != nil {
		d.Close()
		t.Fatal(err)
	}
	d.Close()

	p, err := OpenPagedDatabase(ctx, dir, PageOptions{Cache: 1 << 20, Workspace: 1 << 20})
	if err != nil {
		t.Fatal(err)
	}
	defer p.Close()
	if gen, err := p.Generation(ctx); err != nil || gen != 4 {
		t.Fatalf("Generation: got=%d err=%v", gen, err)
	}
	if gen, err := p.Refresh(ctx); err != nil || gen != 4 {
		t.Fatalf("Refresh no-op: got=%d err=%v", gen, err)
	}
	got, s, err := p.Search(ctx, Query{Text: "alpha", Syntax: true})
	if err != nil || s.Generation != 4 || got.Total != want.Total+1 {
		t.Fatalf("got=%+v wantTotal=%d stats=%+v err=%v", got, want.Total+1, s, err)
	}
	fresh, _, err := p.Search(ctx, Query{Text: "fresh"})
	if err != nil || fresh.Total != 1 {
		t.Fatalf("fresh=%+v err=%v", fresh, err)
	}
	if err := os.WriteFile(filepath.Join(dir, "commit-5"), []byte("corrupt-manifest"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := p.Refresh(ctx); err == nil {
		t.Fatal("expected error refreshing corrupt commit-5")
	}
	if gen, err := p.Generation(ctx); err != nil || gen != 4 {
		t.Fatalf("Generation after corrupt refresh: got=%d err=%v", gen, err)
	}
}

func TestPagedPublishPostings(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	d, err := (NativeClient{}).CreateDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	rows := []Record{
		{Namespace: "docs", ID: "1", Text: "alpha needle parser"},
		{Namespace: "docs", ID: "2", Text: "beta runtime"},
	}
	if _, err = d.Commit(ctx, 1, Changes{Records: rows}); err != nil {
		d.Close()
		t.Fatal(err)
	}
	stats, err := d.PublishPostings(ctx, 2)
	if err != nil || stats.Generation != 3 {
		d.Close()
		t.Fatalf("PublishPostings failed: stats=%+v err=%v", stats, err)
	}
	if _, err = d.Commit(ctx, 3, Changes{Records: []Record{{Namespace: "docs", ID: "3", Text: "alpha needle extra"}}}); err != nil {
		d.Close()
		t.Fatal(err)
	}
	if stats, err = d.PublishPostings(ctx, 4); err != nil || stats.Generation != 5 {
		d.Close()
		t.Fatalf("incremental PublishPostings failed: stats=%+v err=%v", stats, err)
	}
	d.Close()

	p, err := OpenPagedDatabase(ctx, dir, PageOptions{Cache: 1 << 20, Workspace: 1 << 20})
	if err != nil {
		t.Fatal(err)
	}
	defer p.Close()
	got, s, err := p.Search(ctx, Query{Text: "lpha need"})
	if err != nil || s.Generation != 5 || got.Total != 2 {
		t.Fatalf("substring search failed: got=%+v stats=%+v err=%v", got, s, err)
	}
}
