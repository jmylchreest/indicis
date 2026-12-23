// SPDX-License-Identifier: MIT
package search

import (
	"encoding/json"
	"errors"
	"reflect"
	"strings"
	"testing"
)

func compactSite(t *testing.T, threshold uint32) (mapWriter, Collection, []Doc) {
	t.Helper()
	docs := []Doc{{ID: "b", Title: "Search", Body: "Rust rust search"}, {ID: "a", Title: "Rust", Body: "Search"}, {ID: "😀", Body: "other"}}
	fields := func(w float64) Engine {
		return Engine{Type: "fields-v1", Fields: []Field{{Name: "title", Source: "title", Weight: w}, {Name: "body", Source: "body", Weight: 1}}}
	}
	spec := Collection{Engines: map[string]Engine{"plain": {Type: "bm25-v1"}, "boost": fields(4), "flat": fields(1), "tuned": {Type: "bm25-v1"}},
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
