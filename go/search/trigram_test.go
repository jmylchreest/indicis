// Adapted from Colophon search (Apache-2.0). Modified for Indicis.
package search

import (
	"bytes"
	"compress/gzip"
	"encoding/json"
	"sort"
	"testing"
)

func TestTrigrams(t *testing.T) {
	files := mapWriter{}
	m, err := Build([]Doc{{ID: "a", Body: "go aaa"}}, files, BuildOptions{Fuzzy: true})
	if err != nil {
		t.Fatal(err)
	}
	byTerm := map[string][]string{}
	for _, s := range m.Trigrams {
		r, err := gzip.NewReader(bytes.NewReader(files[s.File]))
		if err != nil {
			t.Fatal(err)
		}
		var grams map[string][]string
		if err = json.NewDecoder(r).Decode(&grams); err != nil {
			t.Fatal(err)
		}
		r.Close()
		for gram, terms := range grams {
			for _, term := range terms {
				byTerm[term] = append(byTerm[term], gram)
			}
		}
	}
	for _, grams := range byTerm {
		sort.Strings(grams)
	}
	got := byTerm["go"]
	// "$go$" → $go, go$ (sorted)
	want := []string{"$go", "go$"}
	if !equal(got, want) {
		t.Errorf("trigrams(go) = %v, want %v", got, want)
	}
	// de-duplicated: "aaa" → "$aa","aaa","aa$"
	if g := byTerm["aaa"]; !equal(g, []string{"$aa", "aa$", "aaa"}) {
		t.Errorf("trigrams(aaa) = %v", g)
	}
}

func TestLevenshtein(t *testing.T) {
	cases := []struct {
		a, b string
		want int
	}{
		{"tigris", "tigris", 0},
		{"tigirs", "tigris", 2}, // transposition = 2 edits
		{"wikilnk", "wikilink", 1},
		{"cat", "dog", 3},
	}
	for _, c := range cases {
		ix, err := NewIndex([]Doc{{ID: "doc", Body: c.b}}, BuildOptions{Fuzzy: true})
		if err != nil {
			t.Fatal(err)
		}
		if got := len(ix.Search(c.a, 1)) > 0; got != (c.want <= 2) {
			t.Fatalf("unexpected fuzzy match %q -> %q", c.a, c.b)
		}
	}
}

func TestSearchFuzzyFallback(t *testing.T) {
	docs := []Doc{
		{ID: "/t/", URL: "/t/", Title: "Tigris", Body: "publishing to tigris object storage"},
		{ID: "/w/", URL: "/w/", Title: "Wiki", Body: "resolving wikilinks in obsidian"},
	}
	// Without fuzzy: a typo finds nothing.
	plain, _ := NewIndex(docs, BuildOptions{})
	if got := plain.Search("wikilnk", 0); len(got) != 0 {
		t.Errorf("non-fuzzy typo matched %v, want none", ids(got))
	}
	// With fuzzy: the typo falls back to the trigram+Levenshtein candidate.
	fz, _ := NewIndex(docs, BuildOptions{Fuzzy: true})
	if got := ids(fz.Search("wikilnk", 0)); len(got) != 1 || got[0] != "/w/" {
		t.Errorf(`fuzzy Search("wikilnk") = %v, want [/w/]`, got)
	}
	// Fuzzy-prefix: a short typo reaches the longer term through its start ("wiik" → "wikilinks").
	if got := ids(fz.Search("wiik", 0)); len(got) != 1 || got[0] != "/w/" {
		t.Errorf(`fuzzy-prefix Search("wiik") = %v, want [/w/]`, got)
	}
	// An exact/prefix hit must NOT trigger the fuzzy fallback (clean queries stay clean).
	if got := ids(fz.Search("tigris", 0)); len(got) != 1 || got[0] != "/t/" {
		t.Errorf(`fuzzy Search("tigris") = %v, want [/t/]`, got)
	}
}
