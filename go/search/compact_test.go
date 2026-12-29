// SPDX-License-Identifier: MIT
package search

import (
	"encoding/json"
	"errors"
	"reflect"
	"strings"
	"testing"
)

func titleWeight(weight float64) Engine {
	return Engine{Type: Fields, Fields: []Field{
		{Name: "title", Source: "title", Weight: weight},
		{Name: "body", Source: "body", Weight: 1},
	}}
}

func TestTitleWeightPreservesCards(t *testing.T) {
	docs := []Doc{{ID: "a", Title: "Guide", Body: "deploy"}, {ID: "b", Title: "Deploy", Body: "guide"}}
	spec := Collection{
		Engines: map[string]Engine{"flat": titleWeight(1), "boost": titleWeight(4)},
		Plans:   map[string]Plan{"default": {Engines: []string{"flat"}}, "boost": {Engines: []string{"boost"}}},
	}
	for _, version := range []string{"v2", "v3"} {
		t.Run(version, func(t *testing.T) {
			files := mapWriter{}
			var err error
			if version == "v2" {
				_, err = BuildCollection(docs, files, BuildOptions{}, spec)
			} else {
				_, err = BuildCompact(docs, files, BuildOptions{}, spec, CompactOptions{})
			}
			if err != nil {
				t.Fatal(err)
			}
			reader, err := OpenLazy(files.fsys())
			if err != nil {
				t.Fatal(err)
			}
			defer reader.Close()
			for _, tc := range []struct {
				plan string
				want []Doc
			}{{"default", docs}, {"boost", []Doc{docs[1], docs[0]}}} {
				hits, err := reader.Query("dep", 2, tc.plan)
				if err != nil || len(hits) != 2 {
					t.Fatalf("%s: %v, %v", tc.plan, hits, err)
				}
				if tc.plan == "default" && hits[0].Score != hits[1].Score {
					t.Fatalf("expected equal field scores, got %+v", hits)
				}
				if tc.plan == "boost" && hits[0].Score <= hits[1].Score {
					t.Fatalf("expected a higher title score, got %+v", hits)
				}
				for i, hit := range hits {
					want := tc.want[i]
					if hit.ID != want.ID || hit.Title != want.Title || hit.Text != want.Body {
						t.Fatalf("%s: got %+v, want %+v", tc.plan, hit, want)
					}
				}
			}
		})
	}
}

func compactSite(t *testing.T, threshold uint32) (mapWriter, Collection, []Doc) {
	t.Helper()
	docs := []Doc{{ID: "b", Title: "Search", Body: "Rust rust search"}, {ID: "a", Title: "Rust", Body: "Search"}, {ID: "😀", Body: "other"}}
	spec := Collection{Engines: map[string]Engine{"plain": {Type: "bm25-v1"}, "boost": titleWeight(4), "flat": titleWeight(1), "tuned": {Type: "bm25-v1"}},
		Plans: map[string]Plan{"default": {Engines: []string{"plain"}}, "boost": {Engines: []string{"boost"}}, "flat": {Engines: []string{"flat"}}, "tuned": {Engines: []string{"tuned"}}, "mixed": {Engines: []string{"plain", "boost"}, Fusion: "rrf-v1"}}}
	files := mapWriter{}
	m, err := BuildCompact(docs, files, BuildOptions{Fuzzy: true}, spec, CompactOptions{InlineBytes: threshold, Scoring: map[string]Params{"tuned": {K1: 2, B: 0.3}}})
	if err != nil {
		t.Fatal(err)
	}
	var indexes []json.RawMessage
	if m.Version != 3 || json.Unmarshal(m.Projections, &indexes) != nil || len(indexes) != 3 || len(m.Documents) == 0 || len(m.Fragments) == 0 {
		t.Fatal("expected shared identity and three physical projections")
	}
	return files, spec, docs
}
func TestCompactParity(t *testing.T) {
	for _, threshold := range []uint32{0, 1} {
		files, spec, docs := compactSite(t, threshold)
		for _, name := range []string{"default", "boost", "flat", "mixed", "tuned"} {
			old := mapWriter{}
			opts := BuildOptions{Fuzzy: true}
			if name == "tuned" {
				opts.BM25 = Params{K1: 2, B: 0.3}
			}
			if _, err := BuildCollection(docs, old, opts, spec); err != nil {
				t.Fatal(err)
			}
			v2, err := OpenLazy(old.fsys())
			if err != nil {
				t.Fatal(err)
			}
			for _, mode := range []OpenMode{Lazy, Eager} {
				r, err := OpenWithMode(files.fsys(), "manifest.json", mode)
				if err != nil {
					t.Fatal(err)
				}
				for _, q := range []string{"rust", "sear", "serch", "other", "missing"} {
					want, err := v2.Query(q, 0, name)
					if err != nil {
						t.Fatal(err)
					}
					got, err := r.Query(q, 0, name)
					if err != nil || !reflect.DeepEqual(got, want) {
						t.Fatal(name, mode, q, got, want, err)
					}
				}
				r.Close()
			}
			v2.Close()
		}
	}
}
func TestCompactLazyColumns(t *testing.T) {
	files, _, _ := compactSite(t, 1)
	source := &recordingFS{FS: files.fsys()}
	r, err := OpenLazy(source)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if _, err = r.PostingFiles("rust"); err != nil || len(source.reads) != 1 {
		t.Fatal(err, source.reads)
	}
	if _, err = r.Search("rust", 1); err != nil {
		t.Fatal(err)
	}
	var metadata, cards int
	for _, path := range source.reads {
		if strings.HasPrefix(path, "metadata/") {
			metadata++
		}
		if strings.HasPrefix(path, "fragment/") {
			cards++
		}
	}
	if metadata != 2 || cards != 1 {
		t.Fatal(source.reads)
	}
}
func TestCompactRejectsInvalidTables(t *testing.T) {
	files, _, _ := compactSite(t, 0)
	original := files["manifest.json"]
	for _, edit := range []func(map[string]any){
		func(m map[string]any) { m["analyzer"] = "simple-1" },
		func(m map[string]any) { m["plans"].(map[string]any)["mixed"].(map[string]any)["fusion"] = "rrf-v1" },
		func(m map[string]any) { m["documents"] = []string{"b", "a", "c"} },
		func(m map[string]any) { m["fragments"] = "../cards.json.gz" },
		func(m map[string]any) { m["projections"].([]any)[0].(map[string]any)["lengths"] = []int{2} },
		func(m map[string]any) { m["engines"].(map[string]any)["plain"].(map[string]any)["index"] = 999 },
	} {
		var m map[string]any
		if err := json.Unmarshal(original, &m); err != nil {
			t.Fatal(err)
		}
		edit(m)
		files["manifest.json"], _ = json.Marshal(m)
		if _, err := OpenLazy(files.fsys()); !errors.Is(err, ErrInvalid) {
			t.Fatal(err)
		}
	}
}
