// SPDX-License-Identifier: MIT
package search

import (
	"encoding/json"
	"errors"
	"math"
	"os"
	"reflect"
	"testing"
	"testing/fstest"
)

func planSite(t *testing.T, extra json.RawMessage) fstest.MapFS {
	t.Helper()
	site := mapWriter{}
	_, err := Build([]Doc{{ID: "guide", Title: "Search guide", URL: "/guide/"}}, site, BuildOptions{})
	if err != nil {
		t.Fatal(err)
	}
	data := site["manifest.json"]
	type obj = map[string]any
	plans := obj{
		"default":  obj{"engines": []string{"plain"}},
		"combined": obj{"engines": []string{"plain", "fields"}, "fusion": "weighted-rrf-v1", "weights": []int{1, 2}},
	}
	if extra != nil {
		plans["unused"] = extra
	}
	m, err := json.Marshal(obj{"v": 2, "analyzer": "simple-1", "engines": obj{
		"plain":  obj{"type": "bm25-v1", "ranking": "bm25-v1", "index": json.RawMessage(data)},
		"fields": obj{"type": "fields-v1", "ranking": "best-field-v1", "fields": []obj{{"name": "title", "weight": 3, "index": json.RawMessage(data)}}},
	}, "plans": plans})
	if err != nil {
		t.Fatal(err)
	}
	site["manifest.json"] = m
	return site.fsys()
}

func TestStaticPlans(t *testing.T) {
	site := planSite(t, nil)
	lazy, err := OpenLazy(site)
	if err != nil {
		t.Fatal(err)
	}
	defer lazy.Close()
	paths, err := lazy.PostingFilesForPlan("guide", "combined")
	if err != nil || len(paths) != 1 {
		t.Fatal(paths, err)
	}
	base, err := lazy.Search("guide", 1)
	if err != nil || len(base) != 1 {
		t.Fatal(base, err)
	}
	hits, err := lazy.Query("guide", 1, "combined")
	if err != nil || len(hits) != 1 || hits[0].ID != base[0].ID || math.Abs(hits[0].Score-3.0/61) > 1e-10 {
		t.Fatal(hits, err)
	}
	if _, err := lazy.Query("guide", 1, "unknown"); !errors.Is(err, ErrInvalid) {
		t.Fatal(err)
	}
	ix, err := Open(site)
	if err != nil {
		t.Fatal(err)
	}
	defer ix.Close()
	eager, err := ix.Query("guide", 1, "combined")
	if err != nil || ix.Len() != 1 || !reflect.DeepEqual(eager, hits) {
		t.Fatal(eager, err)
	}
	dir := t.TempDir()
	m, err := ix.Emit(DirWriter(dir))
	if err != nil || m.Version != 2 || len(m.Plans) == 0 || len(m.Engines) == 0 {
		t.Fatal(m, err)
	}
	copyIndex, err := Open(os.DirFS(dir))
	if err != nil {
		t.Fatal(err)
	}
	defer copyIndex.Close()
	replay, err := copyIndex.Query("guide", 1, "combined")
	if err != nil || !reflect.DeepEqual(replay, hits) {
		t.Fatal(replay, err)
	}
}

func TestInvalidUnusedPlans(t *testing.T) {
	data, err := os.ReadFile("../../crates/indicis/tests/invalid_plans.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases []json.RawMessage
	if err := json.Unmarshal(data, &cases); err != nil {
		t.Fatal(err)
	}
	for _, plan := range cases {
		fsys := &recordingFS{FS: planSite(t, plan)}
		if _, err := Open(fsys); !errors.Is(err, ErrInvalid) || len(fsys.reads) != 1 {
			t.Fatalf("%s: %v, %v", plan, err, fsys.reads)
		}
	}
}
