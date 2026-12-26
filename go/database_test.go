package indicis

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"sync"
	"testing"
)

func TestDatabaseCommit(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	c := NativeClient{}
	d, err := c.CreateDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer d.Close()
	if other, err := OpenDatabase(ctx, dir); err != ErrBusy {
		other.Close()
		t.Fatal(err)
	}
	first := []Record{{Namespace: "a", ID: "1", Text: "old"}, {Namespace: "a", ID: "2", Text: "obsolete"}, {Namespace: "b", ID: "1", Text: "unrelated"}}
	s, err := d.Commit(ctx, 1, Changes{Records: first})
	if err != nil || s.Generation != 2 {
		t.Fatal(s, err)
	}
	change := Changes{Records: []Record{first[0], {Namespace: "a", ID: "1", Text: "new"}, first[1]}, Delete: []Key{{"a", "2"}}}
	stopped, cancel := context.WithCancel(ctx)
	cancel()
	if _, err = d.Commit(stopped, 2, change); err != context.Canceled {
		t.Fatal(err)
	}
	if _, err = d.Commit(ctx, 1, change); err != ErrStaleGeneration {
		t.Fatal(err)
	}
	var wg sync.WaitGroup
	for i := 0; i < 8; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			got, stats, err := d.Search(ctx, Query{Text: "new"})
			if err != nil || !((stats.Generation == 2 && got.Total == 0) || (stats.Generation == 3 && got.Total == 1)) {
				t.Errorf("inconsistent %v %v %v", got, stats, err)
			}
		}()
	}
	s, err = d.Commit(ctx, 2, change)
	wg.Wait()
	if err != nil || s.Generation != 3 || s.RequestBytes == 0 {
		t.Fatal(s, err)
	}
	if s, err = d.Refresh(ctx); err != nil || s.ChunksReused == 0 {
		t.Fatal(s, err)
	}
	d.Close()
	d.Close()
	d, err = OpenDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer d.Close()
	if s, err = d.Stats(ctx); err != nil || s.Generation != 3 {
		t.Fatal(s, err)
	}
	for q, want := range map[string]int{"new": 1, "obsolete": 0, "old": 0, "unrelated": 1} {
		got, _, err := d.Search(ctx, Query{Text: q})
		if err != nil || got.Total != want {
			t.Fatal(q, got, err)
		}
	}
}

func TestHostUpdates(t *testing.T) {
	ctx := context.Background()
	c := NativeClient{}
	rows := []Record{{Namespace: "file", ID: "a", Text: "def A"}, {Namespace: "other", ID: "b", Text: "def B"}}
	d, err := c.OpenHost(ctx, 100, rows)
	if err != nil {
		t.Fatal(err)
	}
	defer d.Close()
	file := func(ns, id string) Record { return Record{Namespace: ns, ID: id, Text: "def " + id} }
	for i, step := range []struct {
		delta Changes
		want  []Record
	}{
		{Changes{Records: []Record{file("file", "C")}, Delete: []Key{{"file", "a"}}}, []Record{rows[1], file("file", "C")}},
		{Changes{Records: []Record{file("renamed", "C")}, Delete: []Key{{"file", "C"}}}, []Record{rows[1], file("renamed", "C")}},
		{Changes{Delete: []Key{{"renamed", "C"}}}, []Record{rows[1]}},
		{Changes{Records: rows}, rows},
	} {
		rev := uint64(100 + i)
		s, err := d.Publish(ctx, rev, rev+1, step.delta)
		if err != nil || s.Revision != rev+1 {
			t.Fatal(i, s, err)
		}
		replay, err := d.Publish(ctx, rev, rev+1, step.delta)
		if err != nil || replay.Generation != s.Generation {
			t.Fatal(i, replay, err)
		}
		if _, err = d.Publish(ctx, rev, rev+1, Changes{}); err != ErrStaleGeneration {
			t.Fatal(err)
		}
		q := Query{Text: "def"}
		got, _, err := d.Search(ctx, q)
		if err != nil {
			t.Fatal(err)
		}
		want, err := c.Search(ctx, step.want, q)
		if err != nil || !reflect.DeepEqual(got, want[0]) {
			t.Fatal(i, got, want, err)
		}
	}
	var wg sync.WaitGroup
	for i := 0; i < 12; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			_, _, err := d.Search(ctx, Query{Text: "def"})
			if err != nil && err != ErrClosed {
				t.Error(err)
			}
		}()
	}
	d.Close()
	wg.Wait()
	if _, err = d.Stats(ctx); err != ErrClosed {
		t.Fatal(err)
	}
}

func BenchmarkDatabaseUpdates(b *testing.B) {
	ctx := context.Background()
	c := NativeClient{}
	for _, n := range []int{1, 100} {
		for _, mode := range []string{"host", "durable", "rebuild"} {
			b.Run(fmt.Sprintf("%s/%d", mode, n), func(b *testing.B) {
				rows := symbolRows(10000)
				for i := range rows {
					rows[i].Namespace = fmt.Sprintf("file%05d.go", i)
				}
				var d *Database
				var err error
				if mode == "durable" {
					d, err = c.CreateDatabase(ctx, b.TempDir())
					if err == nil {
						_, err = d.Commit(ctx, 1, Changes{Records: rows})
					}
				} else {
					d, err = c.OpenHost(ctx, 2, rows)
				}
				if err != nil {
					b.Fatal(err)
				}
				defer func() { d.Close() }()
				var s DatabaseStats
				b.ResetTimer()
				for i := 0; i < b.N; i++ {
					for j := range rows[:n] {
						rows[j].Time = int64(i + 1)
					}
					change := Changes{Records: rows[:n]}
					rev := uint64(i + 2)
					switch mode {
					case "durable":
						s, err = d.Commit(ctx, rev, change)
					case "host":
						s, err = d.Publish(ctx, rev, rev+1, change)
					default:
						old := d
						d, err = c.OpenHost(ctx, rev+1, rows)
						if err == nil {
							s, err = d.Stats(ctx)
						}
						old.Close()
					}
					if err != nil {
						b.Fatal(err)
					}
				}
				b.StopTimer()
				b.ReportMetric(float64(s.RequestBytes), "bytes/request")
				b.ReportMetric(float64(s.ChunksReused), "reused/op")
			})
		}
	}
}

func TestDatabaseUncertainWrite(t *testing.T) {
	ctx := context.Background()
	dir := filepath.Join(t.TempDir(), "store")
	if err := os.Mkdir(dir, 0700); err != nil {
		t.Fatal(err)
	}
	d, err := (NativeClient{}).CreateDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer d.Close()
	// Simulate a storage outage during the expected-generation check.
	moved := dir + ".offline"
	if err := os.Rename(dir, moved); err != nil {
		t.Skipf("platform disallows moving a leased directory: %v", err)
	}
	if _, err = d.Commit(ctx, 1, Changes{}); err != ErrAmbiguous {
		t.Fatal(err)
	}
	if _, _, err = d.Search(ctx, Query{Text: "a"}); err != ErrAmbiguous {
		t.Fatal(err)
	}
	d.Close()
	reopened, err := OpenDatabase(ctx, moved)
	if err != nil {
		t.Fatal(err)
	}
	defer reopened.Close()
	if s, e := reopened.Stats(ctx); e != nil || s.Generation != 1 {
		t.Fatal(s, e)
	}
}

type databasePoll struct {
	context.Context
	checks  int
	entered chan struct{}
}

func (c *databasePoll) Err() error {
	c.checks++
	if c.checks == 3 {
		close(c.entered)
		<-c.Done()
	}
	return c.Context.Err()
}

func TestDatabaseCancellationDuringSearch(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	d, err := (NativeClient{}).OpenHost(ctx, 1, symbolRows(256))
	if err != nil {
		t.Fatal(err)
	}
	defer d.Close()
	c := &databasePoll{Context: ctx, entered: make(chan struct{})}
	done := make(chan error, 1)
	go func() { _, _, err := d.Search(c, Query{Text: "HTTPClient"}); done <- err }()
	select {
	case <-c.entered:
	case err := <-done:
		t.Fatalf("missed native poll %v", err)
	}
	closed := make(chan struct{})
	go func() { d.Close(); close(closed) }()
	cancel()
	if err := <-done; err != context.Canceled {
		t.Fatal(err)
	}
	<-closed
}

func TestHostBudgetAcrossPublish(t *testing.T) {
	ctx := context.Background()
	client := symbolClient(true)
	rows := symbolRows(1025)
	for _, limit := range []uint64{1, 64 << 20} {
		pool := NewMemoryBudget(limit)
		d, err := client.OpenHost(ctx, 10, rows)
		if err != nil {
			t.Fatal(err)
		}
		defer d.Close()
		if _, err := d.ConfigureHost(ctx, ResidentOptions{Shared: &MemoryBudget{}}); err != ErrInvalid {
			t.Fatal(err)
		}
		opts := ResidentOptions{Shared: pool, Budget: 64 << 20, Prepare: true, Engines: []Engine{Trigram}}
		m, err := d.ConfigureHost(ctx, opts)
		if err != nil || (m.Postings > 0) != (limit > 1) {
			t.Fatal(m, err)
		}
		replacement := rows[0]
		replacement.Text = "UniqueReplacement"
		delta := Changes{Records: []Record{replacement}, Delete: []Key{{Namespace: "symbols", ID: "1"}}}
		stats, err := d.Publish(ctx, 10, 11, delta)
		if err != nil || stats.Revision != 11 {
			t.Fatal(stats, err)
		}
		updated := append([]Record{replacement}, rows[2:]...)
		for _, text := range []string{"UniqueReplacement", "GetHTTPClient00001", "GetHTTPClient01000"} {
			q := Query{Text: text}
			want, e := client.Search(ctx, updated, q)
			got, meta, err := d.Search(ctx, q)
			if e != nil || err != nil || meta.Revision != 11 || !reflect.DeepEqual(got, want[0]) {
				t.Fatal(text, e, err, meta)
			}
		}
		m, err = d.HostMemory(ctx)
		if err != nil || m.PoolUsed != m.Prepared+m.Postings || m.PoolUsed > limit || (m.Postings > 0) != (limit > 1) {
			t.Fatal(m, err)
		}
		stopped, cancel := context.WithCancel(ctx)
		cancel()
		if _, err := d.ConfigureHost(stopped, ResidentOptions{}); err != context.Canceled {
			t.Fatal(err)
		}
		if after, e := d.HostMemory(ctx); e != nil || after != m {
			t.Fatal(after, e)
		}
		d.Close()
		if used, e := pool.Used(); e != nil || used != 0 {
			t.Fatal(used, e)
		}
	}
}

func TestDeferredWriter(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	d, err := (NativeClient{}).CreateWriter(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer d.Close()
	row := Record{Namespace: "n", ID: "1", Text: "fresh"}
	if _, err = d.Commit(ctx, 1, Changes{Records: []Record{row}}); err != nil {
		t.Fatal(err)
	}
	d.Close()
	w, err := OpenWriter(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	for i := 0; i < 2; i++ {
		r, _, err := w.Search(ctx, Query{Text: "fresh"})
		if err != nil || len(r.Hits) != 1-i {
			t.Fatal(r, err)
		}
		if i == 0 {
			if _, err = w.Commit(ctx, 2, Changes{Delete: []Key{{"n", "1"}}}); err != nil {
				t.Fatal(err)
			}
		}
	}
}
