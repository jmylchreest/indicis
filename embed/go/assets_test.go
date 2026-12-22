package assets_test

import (
	assets "github.com/jmylchreest/indicis/embed/go"
	"github.com/jmylchreest/indicis/embed/go/engines"
	"github.com/jmylchreest/indicis/embed/go/engines/bm25"
	"github.com/jmylchreest/indicis/embed/go/engines/fields"
	"os"
	"testing"
)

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
