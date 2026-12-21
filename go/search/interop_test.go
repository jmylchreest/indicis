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
	baseline, err := NewIndex(docs, BuildOptions{Fuzzy: true})
	if err != nil {
		t.Fatal(err)
	}
	for _, q := range append(append([]string{}, fixtureQueries...), "東京") {
		want, got := baseline.Search(q, 0), idx.Search(q, 0)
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
