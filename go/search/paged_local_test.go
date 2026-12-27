//go:build indicis_local

package search

import (
	"io"
	"testing"
	"testing/fstest"
)

func TestBuildPaged(t *testing.T) {
	docs := []Doc{{ID: "a", Body: "hello world"}, {ID: "b", Body: "hello hello"}}
	next := func() (Doc, error) {
		if len(docs) == 0 {
			return Doc{}, io.EOF
		}
		d := docs[0]
		docs = docs[1:]
		return d, nil
	}
	dst := objects{}
	if err := BuildPaged(next, t.TempDir(), dst, BuildOptions{Fuzzy: true}); err != nil {
		t.Fatal(err)
	}
	files := fstest.MapFS{}
	for name, b := range dst {
		files[name] = &fstest.MapFile{Data: b}
	}
	r, err := OpenLazy(files)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	for _, q := range []string{"hell", "hellp"} {
		hits, err := r.Search(q, 2)
		if err != nil || len(hits) != 2 || hits[0].ID != "b" {
			t.Fatal(q, hits, err)
		}
	}
}
