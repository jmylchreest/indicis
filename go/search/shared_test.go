// SPDX-License-Identifier: MIT
package search

import (
	"errors"
	"io/fs"
	"sync/atomic"
	"testing"
	"time"
)

func TestConcurrentObjectLoads(t *testing.T) {
	files, _, _ := compactSite(t, 1)
	for _, fail := range []bool{false, true} {
		blocked := make(chan struct{})
		resume := make(chan struct{})
		var first atomic.Bool
		var calls atomic.Int32
		var firstPath atomic.Value
		r, err := OpenBudgetedSource(func(path string) ([]byte, error) {
			if path != "manifest.json" && first.CompareAndSwap(false, true) {
				firstPath.Store(path)
				calls.Add(1)
				close(blocked)
				<-resume
				if fail {
					return nil, fs.ErrNotExist
				}
			} else if path == firstPath.Load() {
				calls.Add(1)
			}
			return files[path], nil
		}, "manifest.json", 0)
		if err != nil {
			t.Fatal(err)
		}
		result := make(chan error, 2)
		run := func() {
			hits, err := r.Search("rust", 1)
			if err == nil && len(hits) != 1 {
				err = errors.New("missing hit")
			}
			result <- err
		}
		go run()
		select {
		case <-blocked:
		case <-time.After(5 * time.Second):
			close(resume)
			t.Fatal("loader not reached")
		}
		go run()
		until := time.Now().Add(5 * time.Second)
		for {
			s, e := r.CacheStats()
			if e != nil || time.Now().After(until) {
				close(resume)
				t.Fatal(s, e)
			}
			if s.Loading == 1 && s.Waiting == 1 {
				break
			}
			time.Sleep(time.Millisecond)
		}
		close(resume)
		failures := 0
		for i := 0; i < 2; i++ {
			if e := <-result; e != nil {
				if !errors.Is(e, fs.ErrNotExist) {
					t.Fatal(e)
				}
				failures++
			}
		}
		s, e := r.CacheStats()
		if e != nil || s.Waiting != 0 || s.Loading != 0 || s.Used != 0 {
			t.Fatal(s, e)
		}
		if fail {
			if failures != 1 || calls.Load() != 2 {
				t.Fatal(failures, calls.Load())
			}
		} else if failures != 0 || calls.Load() != 1 || s.Coalesced == 0 {
			t.Fatal(failures, calls.Load(), s)
		}
		r.Close()
	}
}

func TestSharedSnapshotBudget(t *testing.T) {
	files, _, _ := compactSite(t, 1)
	ref, err := OpenAuto(files.fsys(), "manifest.json", 1<<20)
	if err != nil {
		t.Fatal(err)
	}
	base, err := ref.CacheStats()
	ref.Close()
	if err != nil || base.Mode != "full" {
		t.Fatal(base, err)
	}
	pool := NewMemoryBudget(base.Used)
	opts := CacheOptions{Limit: 1 << 20, Automatic: true, Shared: pool}
	a, err := OpenWithCache(files.fsys(), "manifest.json", opts)
	if err != nil {
		t.Fatal(err)
	}
	defer a.Close()
	b, err := OpenWithCache(files.fsys(), "manifest.json", opts)
	if err != nil {
		t.Fatal(err)
	}
	defer b.Close()
	for _, r := range []*Reader{a, b} {
		hits, e := r.Query("rust", 1, "mixed")
		if e != nil || len(hits) != 1 {
			t.Fatal(hits, e)
		}
	}
	stats, err := b.CacheStats()
	if err != nil || stats.Used != 0 || stats.PoolUsed != base.Used || stats.Bypasses == 0 {
		t.Fatal(stats, err)
	}
	a.Close()
	if n, e := pool.Used(); e != nil || n != 0 {
		t.Fatal(n, e)
	}
	if _, e := b.Search("rust", 1); e != nil {
		t.Fatal(e)
	}
	if n, e := pool.Used(); e != nil || n == 0 || n > base.Used {
		t.Fatal(n, e)
	}
	if _, e := b.TrimCache(); e != nil {
		t.Fatal(e)
	}
	if n, e := pool.Used(); e != nil || n != 0 {
		t.Fatal(n, e)
	}
}
