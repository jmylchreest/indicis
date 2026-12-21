package search

import (
	"sync"
	"testing"
)

func TestConcurrentPrefixAndTypo(t *testing.T) {
	idx, err := NewIndex([]Doc{
		{ID: "1", Body: "wikilinks 123 12 2"},
		{ID: "2", Body: "wiki 129"},
		{ID: "3", Body: "zzz"},
	}, BuildOptions{Fuzzy: true})
	if err != nil {
		t.Fatal(err)
	}
	w := mapWriter{}
	if _, err = idx.Emit(w); err != nil {
		t.Fatal(err)
	}
	reopened, err := Open(w.fsys())
	if err != nil {
		t.Fatal(err)
	}
	for _, ix := range []*Index{idx, reopened} {
		var wg sync.WaitGroup
		for i := 0; i < 12; i++ {
			wg.Add(1)
			go func() {
				defer wg.Done()
				for _, q := range []string{"wiik", "wik", "12"} {
					if got := ix.Search(q, 0); len(got) != 2 {
						t.Errorf("%q: got %d", q, len(got))
					}
				}
			}()
		}
		wg.Wait()
	}
}

func TestNamedManifest(t *testing.T) {
	w := mapWriter{}
	if _, err := Build([]Doc{{ID: "a", Body: "東京 search"}}, w, BuildOptions{ManifestName: "preview.json"}); err != nil {
		t.Fatal(err)
	}
	ix, err := OpenManifest(w.fsys(), "preview.json")
	if err != nil {
		t.Fatal(err)
	}
	if len(ix.Search("東", 10)) != 1 {
		t.Fatal("missing prefix")
	}
	if _, err = OpenManifest(w.fsys(), "../preview.json"); err == nil {
		t.Fatal("accepted parent")
	}
}

func TestOptionalPreview(t *testing.T) {
	for _, raw := range []string{`{"excerpt":"Preview"}`, `{"excerpt":"Preview","text":null}`} {
		f, err := readFragment(mapWriter{"frag.json": []byte(raw)}.fsys(), "frag.json")
		if err != nil || f.Text != "" || f.Excerpt != "Preview" {
			t.Fatal("invalid optional preview", err)
		}
	}
}

func TestPublicationRejectsIncompatibleSettingsBeforeWriting(t *testing.T) {
	for _, opts := range []BuildOptions{
		{ManifestName: "../other.json"}, {ManifestName: "hidden/file.json"}, {ManifestName: ".json"},
		{Analyser: func(string) []string { return []string{"custom"} }},
	} {
		w := mapWriter{}
		if _, err := Build(sampleDocs(), w, opts); err == nil || len(w) != 0 {
			t.Fatal("published incompatible v1 index")
		}
	}
}

func TestIncompleteManifestRejected(t *testing.T) {
	for _, raw := range []string{
		`{"analyzer":"simple-1"}`,
		`{"v":1,"analyzer":"simple-1","docCount":1,"docs":{}}`,
	} {
		if _, err := Open(mapWriter{"manifest.json": []byte(raw)}.fsys()); err == nil {
			t.Fatal("accepted invalid manifest")
		}
	}
}

func TestShardExpansionLimit(t *testing.T) {
	raw := make([]byte, maxObject+1)
	copy(raw, "{}")
	for i := 2; i < len(raw); i++ {
		raw[i] = ' '
	}
	packed, err := gzipBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	files := mapWriter{}
	m, err := Build([]Doc{{ID: "doc", Body: "term"}}, files, BuildOptions{})
	if err != nil {
		t.Fatal(err)
	}
	files[m.Shards[0].File] = packed
	if _, err = Open(files.fsys()); err == nil {
		t.Fatal("accepted oversized decoded shard")
	}
}
