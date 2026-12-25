package search

import (
	"errors"
	"os"
	"testing"
)

func TestStaticBoosts(t *testing.T) {
	docs := []Doc{{ID: "a", Title: "Guide", Body: "deploy"}, {ID: "b", Title: "Deploy", Body: "guide"}}
	opts := BuildOptions{Boosts: map[string][]FieldBoost{"b": {{Text: "Deploy", Weight: 3}}}}
	dir := t.TempDir()
	m, err := Build(docs, DirWriter(dir), opts)
	if err != nil {
		t.Fatal(err)
	}
	if m.Docs["a"].Len != 2 || m.Docs["b"].Len != 5 {
		t.Fatal(m.Docs)
	}
	published, err := Open(os.DirFS(dir))
	if err != nil {
		t.Fatal(err)
	}
	defer published.Close()
	private, err := NewIndex(docs, opts)
	if err != nil {
		t.Fatal(err)
	}
	defer private.Close()
	for _, ix := range []*Index{published, private} {
		got, err := ix.SearchChecked("dep", 2)
		if err != nil || len(got) != 2 || got[0].ID != "b" || got[0].Title != "Deploy" || got[0].Text != "guide" {
			t.Fatalf("%+v %v", got, err)
		}
	}
	opts.Analyser = Analyse
	if _, err := NewIndex(docs, opts); !errors.Is(err, ErrInvalid) {
		t.Fatalf("custom analyser with boosts: %v", err)
	}
	for _, bad := range []map[string][]FieldBoost{
		{"missing": {{Text: "deploy", Weight: 1}}},
		{"b": {{Text: "deploy", Weight: 0}}},
		{"b": {{Text: "deploy", Weight: 33}}},
	} {
		if _, err := NewIndex(docs, BuildOptions{Boosts: bad}); !errors.Is(err, ErrInvalid) {
			t.Fatalf("%v: %v", bad, err)
		}
	}
}
