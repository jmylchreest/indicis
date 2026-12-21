package search

import (
	"bytes"
	"encoding/json"
	"math"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
)

// Exercise a real Rust publication with a named manifest, Unicode snippets and typos.
func TestRustPublication(t *testing.T) {
	bin := os.Getenv("INDICIS_BIN")
	if bin == "" {
		t.Skip("set INDICIS_BIN to the release CLI")
	}
	docs := fixtureDocs()
	docs[0].Body += "\n  東京\t" + strings.Repeat("界", 1600)
	input := make([]map[string]any, 0, len(docs))
	for _, d := range docs {
		row := map[string]any{"id": d.ID, "title": d.Title, "url": d.URL, "body": d.Body}
		if d.Meta != nil {
			row["meta"] = d.Meta
		}
		input = append(input, row)
	}
	data, err := json.Marshal(input)
	if err != nil {
		t.Fatal(err)
	}
	dir := filepath.Join(t.TempDir(), "published")
	cmd := exec.Command(bin, "publish", dir, "--manifest", "preview.json")
	cmd.Stdin = bytes.NewReader(data)
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("publish: %v %s", err, out)
	}
	idx, err := OpenManifest(os.DirFS(dir), "preview.json")
	if err != nil {
		t.Fatal(err)
	}
	lazy, err := OpenLazyManifest(os.DirFS(dir), "preview.json")
	if err != nil {
		t.Fatal(err)
	}
	baseline, err := NewIndex(docs, BuildOptions{Fuzzy: true})
	if err != nil {
		t.Fatal(err)
	}
	for _, q := range append(append([]string{}, fixtureQueries...), "東京") {
		want, got := baseline.Search(q, 0), idx.Search(q, 0)
		loaded, err := lazy.Search(q, 0)
		if err != nil || !reflect.DeepEqual(loaded, got) {
			t.Fatalf("lazy mismatch %q: %v", q, err)
		}
		if len(got) != len(want) {
			t.Fatalf("%s: result count", q)
		}
		for i, v := range want {
			w := got[i]
			if v.ID != w.ID || math.Abs(v.Score-w.Score) > 1e-9 || v.Title != w.Title || v.URL != w.URL || v.Text != w.Text || v.Excerpt != w.Excerpt || (len(v.Meta) != 0 && !reflect.DeepEqual(v.Meta, w.Meta)) {
				t.Fatalf("%s: mismatch at %d", q, i)
			}
		}
	}
}

func TestUnicode17(t *testing.T) {
	data, err := os.ReadFile("../../crates/indicis/tests/unicode17.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases [][]json.RawMessage
	if err := json.Unmarshal(data, &cases); err != nil {
		t.Fatal(err)
	}
	for _, row := range cases {
		var input string
		if err := json.Unmarshal(row[0], &input); err != nil {
			t.Fatal(err)
		}
		for i, id := range []string{Simple2ID, Simple2FullID} {
			var want []string
			if err := json.Unmarshal(row[i+1], &want); err != nil {
				t.Fatal(err)
			}
			if got := builtin(id)(input); !reflect.DeepEqual(got, want) {
				t.Fatalf("%s %q: %q != %q", id, input, got, want)
			}
		}
	}
}

func TestUnicode17Publication(t *testing.T) {
	for _, id := range []string{Simple2ID, Simple2FullID} {
		for _, publisher := range []string{"Go", "Rust"} {
			t.Run(id+"/"+publisher, func(t *testing.T) {
				dir := filepath.Join(t.TempDir(), "published")
				const body = "ΜΈΣΟΣ Straße cafe\u0301"
				if publisher == "Go" {
					_, err := Build([]Doc{{ID: "a", URL: "/a", Body: body}}, DirWriter(dir), BuildOptions{AnalyserID: id})
					if err != nil {
						t.Fatal(err)
					}
				} else {
					bin := os.Getenv("INDICIS_BIN")
					if bin == "" {
						t.Skip("set INDICIS_BIN to the CLI")
					}
					cmd := exec.Command(bin, "publish", dir, "--analyser", id, "--no-fuzzy")
					cmd.Stdin = strings.NewReader(`[{"id":"a","url":"/a","title":"","body":"` + body + `"}]`)
					if out, err := cmd.CombinedOutput(); err != nil {
						t.Fatalf("%v %s", err, out)
					}
				}
				index, err := Open(os.DirFS(dir))
				if err != nil {
					t.Fatal(err)
				}
				lazy, err := OpenLazy(os.DirFS(dir))
				if err != nil {
					t.Fatal(err)
				}
				for _, q := range []string{"μέσος", "café", "strasse"} {
					got, err := lazy.Search(q, 1)
					if err != nil || !reflect.DeepEqual(got, index.Search(q, 1)) {
						t.Fatal(q, err)
					}
				}
				if len(index.Search("μέσος", 1)) != 1 || len(index.Search("café", 1)) != 1 || (len(index.Search("strasse", 1)) > 0) != (id == Simple2FullID) {
					t.Fatal("wrong analyser")
				}
			})
		}
	}
}
