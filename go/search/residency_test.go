// SPDX-License-Identifier: MIT
package search

import (
	"errors"
	"io/fs"
	"reflect"
	"sync"
	"testing"
)

func TestBudgetedPlans(t *testing.T) {
	for _, threshold := range []uint32{0, 1} {
		compact, spec, docs := compactSite(t, threshold)
		v1, v2 := mapWriter{}, mapWriter{}
		if _, err := Build(docs, v1, BuildOptions{Fuzzy: true}); err != nil {
			t.Fatal(err)
		}
		if _, err := BuildCollection(docs, v2, BuildOptions{Fuzzy: true}, spec); err != nil {
			t.Fatal(err)
		}
		for version, files := range []mapWriter{v1, v2, compact} {
			plans := []string{"default"}
			if version > 0 {
				plans = append(plans, "boost", "mixed", "flat", "tuned")
			}
			eager, err := OpenWithMode(files.fsys(), "manifest.json", Eager)
			if err != nil {
				t.Fatal(err)
			}
			for _, budget := range []uint64{0, 1, 1024, 1 << 20} {
				source := &recordingFS{FS: files.fsys()}
				reader, err := OpenBudgeted(source, "manifest.json", budget)
				if err != nil {
					t.Fatal(err)
				}
				if len(source.reads) != 1 {
					t.Fatal(source.reads)
				}
				for _, plan := range plans {
					for _, q := range []string{"rust", "serch", "sear", "rust search", "absent", "rust"} {
						want, err := eager.Query(q, 0, plan)
						if err != nil {
							t.Fatal(err)
						}
						got, err := reader.Query(q, 0, plan)
						if err != nil || !reflect.DeepEqual(got, want) {
							t.Fatalf("v%d %d %s %s %v %v %v", version+1, budget, plan, q, err, got, want)
						}
					}
				}
				stats, err := reader.CacheStats()
				if err != nil || stats.Limit != budget || stats.Used > budget || stats.Misses == 0 {
					t.Fatal(stats, err)
				}
				if budget <= 1 && (stats.Used != 0 || stats.Bypasses == 0) {
					t.Fatal(stats)
				}
				if budget == 1024 && stats.Evictions == 0 {
					t.Fatal(stats)
				}
				if budget >= 1<<20 {
					before := len(source.reads)
					if _, err = reader.Search("rust", 1); err != nil || len(source.reads) != before || stats.Hits == 0 {
						t.Fatal(err, source.reads, stats)
					}
					if stats, err = reader.TrimCache(); err != nil || stats.Used != 0 || stats.Entries != 0 {
						t.Fatal(err, stats)
					}
					if _, err = reader.Search("rust", 1); err != nil || len(source.reads) <= before {
						t.Fatal(err, source.reads)
					}
				}
				reader.Close()
				if _, err = reader.CacheStats(); !errors.Is(err, ErrClosed) {
					t.Fatal(err)
				}
			}
			eager.Close()
		}
	}
}

func TestBudgetedObjectSource(t *testing.T) {
	files, _, _ := compactSite(t, 1)
	fail := true
	reader, err := OpenBudgetedSource(func(path string) ([]byte, error) {
		if fail && path != "manifest.json" {
			return nil, fs.ErrNotExist
		}
		return files[path], nil
	}, "manifest.json", 1<<20)
	if err != nil {
		t.Fatal(err)
	}
	defer reader.Close()
	if _, err = reader.Query("rust", 1, "mixed"); !errors.Is(err, fs.ErrNotExist) {
		t.Fatal(err)
	}
	fail = false
	var wg sync.WaitGroup
	for i := 0; i < 8; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for j := 0; j < 12; j++ {
				hits, err := reader.Query("rust", 1, "mixed")
				if err != nil || len(hits) != 1 {
					t.Error(hits, err)
					return
				}
				if j%3 == 0 {
					if _, err = reader.TrimCache(); err != nil {
						t.Error(err)
						return
					}
				}
			}
		}()
	}
	wg.Wait()
}

func TestAutoResidency(t *testing.T) {
	compact, spec, docs := compactSite(t, 1)
	v1, v2 := mapWriter{}, mapWriter{}
	if _, err := Build(docs, v1, BuildOptions{Fuzzy: true}); err != nil {
		t.Fatal(err)
	}
	if _, err := BuildCollection(docs, v2, BuildOptions{Fuzzy: true}, spec); err != nil {
		t.Fatal(err)
	}
	for version, files := range []mapWriter{v1, v2, compact} {
		plan := "default"
		if version > 0 {
			plan = "mixed"
		}
		eager, err := OpenWithMode(files.fsys(), "manifest.json", Eager)
		if err != nil {
			t.Fatal(err)
		}
		for _, limit := range []uint64{0, 1, 1024, 1 << 20} {
			source := &recordingFS{FS: files.fsys()}
			r, err := OpenAuto(source, "manifest.json", limit)
			if err != nil {
				t.Fatal(err)
			}
			s, err := r.CacheStats()
			want := "budgeted"
			if limit == 0 {
				want = "lazy"
			} else if limit == 1<<20 {
				want = "full"
			}
			if err != nil || s.Mode != want || s.Used > limit || s.Pinned != 0 || s.Evictions != 0 {
				t.Fatal(version, limit, s, err)
			}
			before := len(source.reads)
			if limit <= 1 && before != 1 {
				t.Fatal(source.reads)
			}
			for _, q := range []string{"rust", "serch", "other", "absent"} {
				ref, err := eager.Query(q, 0, plan)
				if err != nil {
					t.Fatal(err)
				}
				hits, err := r.Query(q, 0, plan)
				if err != nil || !reflect.DeepEqual(ref, hits) {
					t.Fatal(version, limit, q, hits, ref, err)
				}
			}
			after, err := r.CacheStats()
			if err != nil || after.Decoded == 0 || after.Used > limit {
				t.Fatal(after, err)
			}
			if want == "full" && (len(source.reads) != before || s.Decoded != after.Decoded) {
				t.Fatal(s, after)
			}
			trimmed, err := r.TrimCache()
			if err != nil || trimmed.Used != 0 || trimmed.Mode == "full" {
				t.Fatal(trimmed, err)
			}
			if _, err = r.Query("rust", 1, plan); err != nil || len(source.reads) == before {
				t.Fatal(err)
			}
			r.Close()
		}
		eager.Close()
	}
}

func TestAutoSourceErrors(t *testing.T) {
	files, _, _ := compactSite(t, 1)
	get := func(path string) ([]byte, error) {
		if path == "manifest.json" {
			return files[path], nil
		}
		return nil, fs.ErrNotExist
	}
	if _, err := OpenAutoSource(get, "manifest.json", 1<<20); !errors.Is(err, fs.ErrNotExist) {
		t.Fatal(err)
	}
	r, err := OpenAutoSource(get, "manifest.json", 0)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if _, err = r.Search("rust", 1); !errors.Is(err, fs.ErrNotExist) {
		t.Fatal(err)
	}
}
