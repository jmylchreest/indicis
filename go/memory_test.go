package indicis

import (
	"context"
	"errors"
	"fmt"
	"os"
	"testing"
	"time"

	"github.com/jmylchreest/indicis/go/search"
)

func TestStaticAndResidentPool(t *testing.T) {
	ctx := context.Background()
	pool := NewResources(ResourceLimits{Retained: 64 << 20, StaticCache: 1 << 20, Derived: 32 << 20})
	dir := t.TempDir()
	if _, err := search.Build([]search.Doc{{ID: "a", Body: "rust"}}, search.DirWriter(dir), search.BuildOptions{}); err != nil {
		t.Fatal(err)
	}
	s, err := search.OpenWithCache(os.DirFS(dir), "manifest.json", search.CacheOptions{Limit: 1 << 20, Automatic: true, Shared: pool})
	if err != nil {
		t.Fatal(err)
	}
	defer s.Close()
	stats, err := s.CacheStats()
	if err != nil || stats.Used == 0 {
		t.Fatal(stats, err)
	}
	r, err := symbolClient(true).Open(ctx, symbolRows(256))
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if err := r.Configure(ctx, ResidentOptions{Shared: pool, Engines: []Engine{Trigram}, Prepare: true, Budget: 1 << 24}); err != nil {
		t.Fatal(err)
	}
	mem, err := r.Memory()
	if err != nil || mem.Postings == 0 {
		t.Fatal(mem, err)
	}
	check := func(want uint64) {
		t.Helper()
		if n, e := pool.Used(); e != nil || n != want {
			t.Fatal(n, e, want)
		}
	}
	check(stats.Used + mem.Prepared + mem.Postings)
	usage, err := pool.Usage()
	if err != nil || usage.StaticCache != stats.Used || usage.Derived != mem.Prepared+mem.Postings {
		t.Fatal(usage, err)
	}
	s.Close()
	check(mem.Prepared + mem.Postings)
	r.Close()
	check(0)
}

func TestBudget(t *testing.T) {
	for _, n := range []int{1, 5, 20} {
		t.Run(fmt.Sprint(n), func(t *testing.T) {
			ctx := context.Background()
			opts := ResidentOptions{Engines: []Engine{Trigram}, Prepare: true, Budget: 64 << 20}
			open := func() *Resident {
				r, err := symbolClient(true).Open(ctx, symbolRows(256))
				if err != nil {
					t.Fatal(err)
				}
				t.Cleanup(r.Close)
				return r
			}
			probe := open()
			if err := probe.Configure(ctx, opts); err != nil {
				t.Fatal(err)
			}
			mem, err := probe.Memory()
			if err != nil || mem.Prepared == 0 || mem.Postings == 0 || mem.Base == 0 {
				t.Fatal(mem, err)
			}
			probe.Close()
			cap := mem.Prepared + mem.Postings
			pool := NewMemoryBudget(cap)
			opts.Shared = pool
			views := make([]*Resident, n)
			q := Query{Text: "GetHTTPClient00001"}
			force := Selection{Engines: []Engine{Trigram}}
			for i := range views {
				r := open()
				views[i] = r
				if err = r.Configure(ctx, opts); err != nil {
					t.Fatal(err)
				}
				d, err := r.Memory()
				if err != nil || d.PoolUsed != cap {
					t.Fatal(d, err)
				}
				if i > 0 {
					if _, err = r.Explain(ctx, q, force); !errors.Is(err, ErrUnavailable) {
						t.Fatal(err)
					}
				}
			}
			if err = views[0].Configure(ctx, ResidentOptions{}); err != nil {
				t.Fatal(err)
			}
			if n, err := pool.Used(); err != nil || n != 0 {
				t.Fatal(n, err)
			}
			if got, err := views[0].Search(ctx, q); err != nil || got[0].Total != 1 {
				t.Fatal(got, err)
			}
			last := views[len(views)-1]
			start := time.Now()
			if err = last.Configure(ctx, opts); err != nil {
				t.Fatal(err)
			}
			if got, _, err := last.SearchWith(ctx, q, force, false); err != nil || got.Total != 1 {
				t.Fatal(got, err)
			}
			t.Logf("base=%d derived=%d reheat=%s", mem.Base, cap, time.Since(start))
			last.Close()
			if n, err := pool.Used(); err != nil || n != 0 {
				t.Fatal(n, err)
			}
		})
	}
}
