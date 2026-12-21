// SPDX-License-Identifier: MIT
package search

import (
	"reflect"
	"strings"
	"testing"
	"unicode/utf8"
)

func TestSkipOversizedPassages(t *testing.T) {
	// Byte length matters even when whitespace collapses to a single space.
	body := strings.Repeat("界 ", 800)
	const tail = "lateword"
	exact := body + strings.Repeat(" ", (1<<20)-len(body)-len(tail)) + tail
	docs := []Doc{
		{ID: "large", Body: "x" + exact},
		{ID: "normal", Body: body + tail},
		{ID: "boundary", Body: exact},
	}
	files := mapWriter{}
	if _, err := Build(docs, files, BuildOptions{Passages: true}); err == nil || len(files) != 0 {
		t.Fatal("strict publication should fail before writing")
	}
	baseline, err := NewIndex(docs, BuildOptions{})
	if err != nil {
		t.Fatal(err)
	}
	want := baseline.Search(tail, 0)
	if len(want) != len(docs) {
		t.Fatal("late terms missing from baseline")
	}
	m, err := Build(docs, files, BuildOptions{Passages: true, SkipOversizedPassages: true})
	if err != nil {
		t.Fatal(err)
	}
	mem := files.fsys()
	for id, doc := range m.Docs {
		f, err := readFragment(mem, doc.Frag)
		if err != nil {
			t.Fatal(err)
		}
		if utf8.RuneCountInString(f.Text) != snippetTextCap || strings.Contains(f.Text, tail) {
			t.Fatal("wrong preview", id)
		}
		if id == "large" {
			if f.Passages != "" {
				t.Fatal("oversized body leaked a passage directory")
			}
		} else if f.Passages == "" || mem[f.Passages] == nil {
			t.Fatal("missing passage directory", id)
		}
	}
	for _, mode := range []OpenMode{Lazy, Eager} {
		reader, err := OpenWithMode(mem, "manifest.json", mode)
		if err != nil {
			t.Fatal(err)
		}
		got, err := reader.Search(tail, 0)
		if err != nil || !reflect.DeepEqual(got, want) {
			t.Fatalf("mode %v changed ranking or previews: %v", mode, err)
		}
	}
}
