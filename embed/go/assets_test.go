package assets_test

import (
	"os"
	"testing"

	assets "github.com/jmylchreest/indicis/embed/go"
	"github.com/jmylchreest/indicis/embed/go/engines"
	"github.com/jmylchreest/indicis/embed/go/engines/bm25"
	"github.com/jmylchreest/indicis/embed/go/engines/fields"
)

func TestStandalone(t *testing.T) {
	files := assets.Standalone()
	if len(files) != 2 {
		t.Fatalf("unexpected standalone file count: %d", len(files))
	}
	for _, name := range []string{"search.js", "LICENSE"} {
		data, err := os.ReadFile("../../js/" + name)
		if err != nil || len(data) == 0 || files[name] != string(data) {
			t.Fatalf("standalone asset %s differs: %v", name, err)
		}
	}
	delete(files, "search.js")
	if assets.Standalone()["search.js"] == "" {
		t.Fatal("caller changed the next bundle")
	}
}

func TestSelection(t *testing.T) {
	type object = map[string]any
	v1 := object{"v": 1, "analyzer": "simple-1"}
	v2 := object{"v": 2, "analyzer": "simple-2-full", "engines": object{"title": object{"type": "fields-v1"}}}
	for _, tc := range []struct {
		modules []assets.Module
		inputs  []any
		want    []string
	}{
		{[]assets.Module{bm25.Module}, []any{v1}, []string{"bm25.js"}},
		{[]assets.Module{bm25.Module}, []any{object{"v": 4, "analyzer": "simple-1"}}, []string{"bm25.js"}},
		{[]assets.Module{bm25.Module}, []any{object{"v": 1, "analyzer": "identifier-1"}}, []string{"bm25.js"}},
		{[]assets.Module{bm25.Module}, []any{object{"v": 3, "analyzer": "identifier", "engines": object{"plain": object{"type": "bm25"}}}}, []string{"bm25.js"}},
		{engines.All, []any{object{"v": 5, "analyzer": "unicode", "engines": object{"combined": object{"type": "fields", "ranking": "bm25f"}}}}, []string{"fields.js", "unicode.js"}},
		{engines.All, []any{v2}, []string{"fields.js", "unicode.js"}},
		{engines.All, []any{v1, v2, v1}, []string{"bm25.js", "fields.js", "unicode.js"}},
		{[]assets.Module{fields.Module}, []any{v2}, nil},
		{engines.All, []any{object{"v": 3, "analyzer": "simple-1"}}, nil},
		{engines.All, []any{object{"v": 2, "analyzer": "simple-1", "engines": object{"a": object{"type": "unknown"}}}}, nil},
	} {
		files, err := assets.FromManifests(tc.modules, tc.inputs...)
		if tc.want == nil {
			if err == nil {
				t.Fatalf("accepted %v", tc.inputs)
			}
			continue
		}
		if err != nil || len(files) != len(tc.want)+3 {
			t.Fatalf("got %d files, %v", len(files), err)
		}
		for _, name := range append(tc.want, "reader.js", "scorer.js", "LICENSE") {
			data, err := os.ReadFile("../../js/dist/" + name)
			if err != nil || files[name] != string(data) {
				t.Fatalf("asset %s differs: %v", name, err)
			}
		}
	}
	if len(assets.Files(engines.All...)) != 6 {
		t.Fatal("incomplete default bundle")
	}
}
