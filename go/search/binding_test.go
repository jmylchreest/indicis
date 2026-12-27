package search

import (
	"errors"
	"runtime"
	"slices"
	"strings"
	"testing"
)

type testSink func(string, []byte) error

func (f testSink) Put(name string, data []byte) error { return f(name, data) }

func TestBindingWriter(t *testing.T) {
	sentinel := errors.New("sink unavailable")
	n := 0
	_, err := Build(fixtureDocs(), testSink(func(_ string, _ []byte) error { n++; runtime.GC(); return sentinel }), BuildOptions{})
	if !errors.Is(err, sentinel) || n != 1 {
		t.Fatal(n, err)
	}
	defer func() {
		if recover() != sentinel {
			t.Fatal("lost writer panic")
		}
	}()
	_, _ = Build(fixtureDocs(), testSink(func(_ string, _ []byte) error { panic(sentinel) }), BuildOptions{})
}

func TestBindingCustomAnalyser(t *testing.T) {
	ix, err := NewIndex(fixtureDocs(), BuildOptions{Analyser: func(string) []string { return []string{"custom"} }})
	if err != nil {
		t.Fatal(err)
	}
	if len(ix.Search("absent", 0)) != ix.Len() {
		t.Fatal("lost custom tokens")
	}
	if _, err = ix.Emit(mapWriter{}); err == nil {
		t.Fatal("published private tokens")
	}
}

func TestBindingParameters(t *testing.T) {
	opts := BuildOptions{BM25: Params{K1: 2, B: 0.4}, Passages: true, Fuzzy: true, ManifestName: "docs.json"}
	files := mapWriter{}
	m, err := Build(fixtureDocs(), files, opts)
	if err != nil || m.BM25 != opts.BM25 {
		t.Fatal(m, err)
	}
	r, err := OpenManifest(files.fsys(), opts.ManifestName)
	if err != nil {
		t.Fatal(err)
	}
	runtime.GC()
	if len(r.Search("tigris", 1)) != 1 {
		t.Fatal("lost snapshot")
	}
}

func TestCheckedSearch(t *testing.T) {
	ix, err := NewIndex(fixtureDocs(), BuildOptions{})
	if err != nil {
		t.Fatal(err)
	}
	hits, err := ix.SearchChecked("tigris", 1)
	if err != nil || len(hits) != 1 {
		t.Fatal(hits, err)
	}
	hits, err = ix.SearchChecked("missingterm", 1)
	if err != nil || len(hits) != 0 {
		t.Fatal(hits, err)
	}
	if miss := ix.Search("missingterm", 1); miss == nil || len(miss) != 0 {
		t.Fatal(miss)
	}
	query := strings.Repeat("a", 4097)
	if hits, err = ix.SearchChecked(query, 1); !errors.Is(err, ErrLimit) || hits != nil {
		t.Fatal(hits, err)
	}
	if hits = ix.Search(query, 1); hits != nil {
		t.Fatal(hits)
	}
}

func TestCheckedAnalyse(t *testing.T) {
	terms, err := AnalyseChecked("Hello, WORLD")
	if err != nil || !slices.Equal(terms, []string{"hello", "world"}) {
		t.Fatal(terms, err)
	}
}

func TestCustomEmptyTerms(t *testing.T) {
	ix, err := NewIndex(fixtureDocs(), BuildOptions{Analyser: func(text string) []string {
		if text == "tigris" {
			return nil
		}
		return []string{"tigris"}
	}})
	if err != nil {
		t.Fatal(err)
	}
	if hits, err := ix.SearchChecked("tigris", 1); err != nil || len(hits) != 0 {
		t.Fatal(hits, err)
	}
}

func TestPassageReplay(t *testing.T) {
	source, dst := mapWriter{}, mapWriter{}
	_, err := Build([]Doc{{ID: "one", Body: strings.Repeat("hello world ", 300)}}, source, BuildOptions{Passages: true})
	if err != nil {
		t.Fatal(err)
	}
	ix, err := Open(source.fsys())
	if err != nil {
		t.Fatal(err)
	}
	if _, err = ix.Emit(dst); err != nil {
		t.Fatal(err)
	}
	for path, data := range source {
		if !slices.Equal(data, dst[path]) {
			t.Errorf("missing or changed %s", path)
		}
	}
	for path := range source {
		if strings.HasPrefix(path, "passage/") {
			broken := source.fsys()
			delete(broken, path)
			if _, err := Open(broken); err == nil {
				t.Fatalf("accepted missing %s", path)
			}
		}
	}
}

func TestRejectMalformedID(t *testing.T) {
	docs := []Doc{{ID: "abc\xff", Body: "hello"}}
	files := mapWriter{}
	if _, err := Build(docs, files, BuildOptions{}); err == nil || len(files) > 0 {
		t.Error("published malformed ID")
	}
	if _, err := NewIndex(docs, BuildOptions{}); err == nil {
		t.Error("accepted malformed ID")
	}
}

func TestReaderClose(t *testing.T) {
	files := mapWriter{}
	if _, err := Build(fixtureDocs(), files, BuildOptions{}); err != nil {
		t.Fatal(err)
	}
	for _, mode := range []OpenMode{Lazy, Eager} {
		r, err := OpenWithMode(files.fsys(), "manifest.json", mode)
		if err != nil {
			t.Fatal(err)
		}
		copyIndex := *r.base
		done := make(chan error)
		go func() {
			for i := 0; i < 50; i++ {
				_, err := r.Search("tigris", 1)
				if err != nil {
					done <- err
					return
				}
			}
			done <- nil
		}()
		copyIndex.Close()
		r.Close()
		if err := <-done; err != nil && !errors.Is(err, ErrClosed) {
			t.Fatal(err)
		}
		if _, err = r.Search("tigris", 1); !errors.Is(err, ErrClosed) {
			t.Fatal(err)
		}
		if _, err = r.PostingFiles("tigris"); !errors.Is(err, ErrClosed) {
			t.Fatal(err)
		}
		if _, err = copyIndex.Emit(mapWriter{}); !errors.Is(err, ErrClosed) {
			t.Fatal(err)
		}
	}
}

func TestRejectInvalidPublication(t *testing.T) {
	for _, id := range []string{"", "bad\xff"} {
		if _, err := NewIndex([]Doc{{ID: id}}, BuildOptions{}); !errors.Is(err, ErrInvalid) {
			t.Fatal(err)
		}
	}
}

func TestCustomQueryLimits(t *testing.T) {
	ix, err := NewIndex(fixtureDocs(), BuildOptions{Analyser: func(s string) []string {
		switch s {
		case "many":
			return strings.Fields(strings.Repeat("word ", 65))
		case "long":
			return []string{strings.Repeat("λ", 129)}
		case "boundary":
			return strings.Fields(strings.Repeat(strings.Repeat("λ", 128)+" ", 64))
		}
		return []string{"word"}
	}})
	if err != nil {
		t.Fatal(err)
	}
	defer ix.Close()
	for _, query := range []string{"many", "long", strings.Repeat("λ", 2049)} {
		if hits, err := ix.SearchChecked(query, 1); hits != nil || !errors.Is(err, ErrLimit) {
			t.Fatal(hits, err)
		}
	}
	if _, err := ix.SearchChecked("boundary", 1); err != nil {
		t.Fatal(err)
	}
}
