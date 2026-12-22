// SPDX-License-Identifier: MIT
package search

import (
	"bytes"
	"encoding/json"
	"errors"
	"math"
	"strings"
	"testing"
)

func fieldCollection() Collection {
	return Collection{Engines: map[string]Engine{"parts": {Type: "fields-v1", Fields: []Field{
		{Name: "heading", Weight: 3, Source: "custom", Text: map[string]string{"a": "orbit", "b": ""}},
		{Name: "body", Weight: 1, Source: "body"},
	}}}, Plans: map[string]Plan{"default": {Engines: []string{"parts"}}}}
}

func TestCollectionPublication(t *testing.T) {
	docs := []Doc{{ID: "b", Title: "unindexed", Body: "orbit"}, {ID: "a", Title: "Original", Body: strings.Repeat("word ", 400) + "lateword", URL: "/a"}}
	opts := BuildOptions{Passages: true, Fuzzy: true, ManifestName: "site.json"}
	baseline := mapWriter{}
	full, err := Build(docs, baseline, opts)
	if err != nil {
		t.Fatal(err)
	}
	site := mapWriter{}
	last := ""
	sink := testSink(func(path string, b []byte) error {
		if _, found := site[path]; found {
			return errors.New("duplicate write: " + path)
		}
		last = path
		return site.Put(path, b)
	})
	m, err := BuildCollection(docs, sink, opts, fieldCollection())
	if err != nil || last != "site.json" || m.Version != 2 {
		t.Fatal(err, last, m)
	}
	var engines map[string]struct{ Fields []struct{ Index Manifest } }
	if err = json.Unmarshal(m.Engines, &engines); err != nil {
		t.Fatal(err)
	}
	fields := engines["parts"].Fields
	if len(fields) != 2 || fields[0].Index.Docs["b"].Len != 0 || fields[1].Index.Docs["b"].Len != 1 {
		t.Fatal(fields)
	}
	expected := map[string]bool{"site.json": true}
	for path, b := range baseline {
		if strings.HasPrefix(path, "fragment/") || strings.HasPrefix(path, "passage/") {
			expected[path] = true
			if !bytes.Equal(b, site[path]) {
				t.Fatal("missing original display data", path)
			}
		}
	}
	for _, field := range fields {
		for id, d := range full.Docs {
			if field.Index.Docs[id].Frag != d.Frag {
				t.Fatal("unshared card", id)
			}
		}
		for _, routes := range [][]ShardEntry{field.Index.Shards, field.Index.Trigrams} {
			if len(routes) == 0 {
				t.Fatal("missing routes")
			}
			for _, sh := range routes {
				expected[sh.File] = true
			}
		}
	}
	for path := range site {
		if !expected[path] {
			t.Fatal("orphan", path)
		}
	}
	for path := range expected {
		if _, ok := site[path]; !ok {
			t.Fatal("missing", path)
		}
	}
	reader, err := OpenLazyManifest(site.fsys(), "site.json")
	if err != nil {
		t.Fatal(err)
	}
	defer reader.Close()
	hits, err := reader.Search("orbit", 0)
	if err != nil || len(hits) != 2 || hits[0].Title != "Original" || hits[0].URL != "/a" {
		t.Fatal(hits, err)
	}
	hits, err = reader.Search("lateword", 1)
	if err != nil || len(hits) != 1 || hits[0].ID != "a" || !strings.HasPrefix(hits[0].Text, "word") {
		t.Fatal(hits, err)
	}
}

func TestCollectionFusion(t *testing.T) {
	c := fieldCollection()
	c.Engines["plain"] = Engine{Type: "bm25-v1"}
	c.Plans["both"] = Plan{Engines: []string{"plain", "parts"}, Fusion: "rrf-v1"}
	site := mapWriter{}
	_, err := BuildCollection([]Doc{{ID: "a", Title: "orbit"}, {ID: "b"}}, site, BuildOptions{}, c)
	if err != nil {
		t.Fatal(err)
	}
	r, err := OpenLazy(site.fsys())
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	hits, err := r.Query("orbit", 1, "both")
	if err != nil || len(hits) != 1 || math.Abs(hits[0].Score-2.0/61) > 1e-10 {
		t.Fatal(hits, err)
	}
}

func TestCollectionErrors(t *testing.T) {
	docs := []Doc{{ID: "a"}, {ID: "b"}}
	for _, change := range []func(Collection){
		func(c Collection) { delete(c.Plans, "default") },
		func(c Collection) { c.Engines["parts"].Fields[0].Source = "body" },
		func(c Collection) { c.Engines["parts"] = Engine{Type: "bm25-v1", Fields: c.Engines["parts"].Fields} },
		func(c Collection) { c.Plans["bad"] = Plan{Engines: []string{"absent"}} },
		func(c Collection) { c.Engines["parts"].Fields[0].Weight = 0 },
		func(c Collection) { delete(c.Engines["parts"].Fields[0].Text, "b") },
		func(c Collection) { c.Engines["parts"].Fields[0].Text["extra"] = "bad" },
		func(c Collection) { c.Engines["unused"] = Engine{Type: "bm25-v1"} },
	} {
		c := fieldCollection()
		change(c)
		site := mapWriter{}
		if m, err := BuildCollection(docs, site, BuildOptions{}, c); !errors.Is(err, ErrInvalid) || m != nil || len(site) != 0 {
			t.Fatal(m, err, len(site))
		}
	}
	sentinel := errors.New("writer failed")
	sink := testSink(func(string, []byte) error { return sentinel })
	if m, err := BuildCollection(docs, sink, BuildOptions{}, fieldCollection()); m != nil || !errors.Is(err, sentinel) {
		t.Fatal(m, err)
	}
}

func TestCollectionBM25MatchesV1(t *testing.T) {
	docs := sampleDocs()
	spec := Collection{
		Engines: map[string]Engine{"plain": {Type: "bm25-v1"}},
		Plans:   map[string]Plan{"default": {Engines: []string{"plain"}}},
	}
	opts := BuildOptions{Fuzzy: true}
	v1, v2 := mapWriter{}, mapWriter{}
	if _, err := Build(docs, v1, opts); err != nil {
		t.Fatal(err)
	}
	if _, err := BuildCollection(docs, v2, opts, spec); err != nil {
		t.Fatal(err)
	}
	delete(v1, "manifest.json")
	delete(v2, "manifest.json")
	if len(v1) != len(v2) {
		t.Fatal(len(v1), len(v2))
	}
	for name, data := range v1 {
		if !bytes.Equal(data, v2[name]) {
			t.Fatal(name)
		}
	}
}
