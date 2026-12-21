// SPDX-License-Identifier: MIT
package search

import (
	"fmt"
	"io/fs"
	"reflect"
	"testing"
)

type recordingFS struct {
	fs.FS
	reads []string
}

func (f *recordingFS) Open(name string) (fs.File, error) {
	f.reads = append(f.reads, name)
	return f.FS.Open(name)
}

func TestReaderModes(t *testing.T) {
	files := mapWriter{}
	m, err := Build(fixtureDocs(), files, BuildOptions{Fuzzy: true, AnalyserID: Simple2ID})
	if err != nil {
		t.Fatal(err)
	}
	mem := files.fsys()
	if _, err := OpenWithMode(mem, "manifest.json", 99); err == nil {
		t.Fatal("accepted unknown mode")
	}
	eager, err := OpenWithMode(mem, "manifest.json", Eager)
	if err != nil {
		t.Fatal(err)
	}
	log := &recordingFS{FS: mem}
	lazy, err := OpenLazy(log)
	if err != nil {
		t.Fatal(err)
	}
	paths, err := lazy.PostingFiles("RUST ru")
	if err != nil || len(paths) != 1 || !reflect.DeepEqual(log.reads, []string{"manifest.json"}) {
		t.Fatal(paths, log.reads, err)
	}
	got, err := lazy.Search("rust ru", 1)
	if err != nil || len(got) != 1 || !reflect.DeepEqual(log.reads, []string{"manifest.json", paths[0], m.Docs["/rust/"].Frag}) {
		t.Fatal(got, log.reads, err)
	}
	for _, q := range fixtureQueries {
		want, err := eager.Search(q, 0)
		if err != nil {
			t.Fatal(err)
		}
		got, err := lazy.Search(q, 0)
		if err != nil || !reflect.DeepEqual(want, got) {
			t.Fatalf("%q: %v %v %v", q, want, got, err)
		}
	}
	delete(mem, paths[0])
	if _, err := lazy.Search("rust", 1); err == nil {
		t.Fatal("missing postings hidden")
	}
	if got, err := lazy.Search("bread", 1); err != nil || len(got) != 1 {
		t.Fatal(got, err)
	}
}

func TestEmptyRoutes(t *testing.T) {
	files := mapWriter{}
	m, err := Build(nil, files, BuildOptions{AnalyserID: Simple2ID})
	if err != nil || m.Shards == nil {
		t.Fatal("empty routes must serialise as an array", err)
	}
	r, err := OpenLazy(files.fsys())
	if err != nil {
		t.Fatal(err)
	}
	if hits, err := r.Search("test", 1); err != nil || len(hits) != 0 {
		t.Fatal(hits, err)
	}
}

func TestInvalidRoutes(t *testing.T) {
	for _, routes := range []string{
		`[{"lo":"a","hi":"g","file":"one"},{"lo":"g","hi":"z","file":"two"}]`,
		`[{"lo":"zz","hi":"zz","file":"one"}]`,
		`[{"lo":"z","hi":"a","file":"one"}]`,
	} {
		files := mapWriter{"manifest.json": []byte(`{"v":1,"analyzer":"simple-2","docs":{},"shards":` + routes + `}`)}
		for _, mode := range []OpenMode{Eager, Lazy} {
			if _, err := OpenWithMode(files.fsys(), "manifest.json", mode); err == nil {
				t.Fatal("invalid route accepted", routes)
			}
		}
	}
}

// BenchmarkStaticReader isolates manifest parsing, decompression and ranking
// from network and disk latency. Both modes read the same emitted bytes.
func BenchmarkStaticReader(b *testing.B) {
	docs := make([]Doc, 1000)
	for i := range docs {
		id := fmt.Sprintf("page%04d", i)
		docs[i] = Doc{ID: id, URL: "/" + id, Title: id, Body: "Deploy a release with rollback and monitoring"}
	}
	files := mapWriter{}
	if _, err := Build(docs, files, BuildOptions{AnalyserID: Simple2ID, Fuzzy: true}); err != nil {
		b.Fatal(err)
	}
	mem := files.fsys()
	for _, tc := range []struct {
		name string
		mode OpenMode
	}{{"eager", Eager}, {"lazy", Lazy}} {
		for _, phase := range []string{"first", "repeat"} {
			b.Run(tc.name+"/"+phase, func(b *testing.B) {
				open := func() *Reader {
					r, err := OpenWithMode(mem, "manifest.json", tc.mode)
					if err != nil {
						b.Fatal(err)
					}
					return r
				}
				reader := open()
				b.ResetTimer()
				for i := 0; i < b.N; i++ {
					if phase == "first" {
						reader = open()
					}
					hits, err := reader.Search("roll", 5)
					if err != nil || len(hits) != 5 || hits[0].ID != "page0000" {
						b.Fatal("unexpected result", err)
					}
				}
			})
		}
	}
}
