//go:build indicis_local

package search

import (
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"os"
	"os/exec"
	"reflect"
	"strings"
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

func pagedStream(rows ...PagedDocument) func() (PagedDocument, error) {
	return func() (PagedDocument, error) {
		if len(rows) == 0 {
			return PagedDocument{}, io.EOF
		}
		d := rows[0]
		rows = rows[1:]
		return d, nil
	}
}

func pagedPlans(headings map[string]string) Collection {
	fields := []Field{{Name: "title", Source: "title", Weight: 3}, {Name: "heading", Source: "custom", Text: headings, Weight: 2}, {Name: "body", Source: "body", Weight: 1}}
	alt := append([]Field(nil), fields...)
	alt[1].Weight = 5
	return Collection{
		Engines: map[string]Engine{
			"best":      {Type: Fields, Fields: fields},
			"alternate": {Type: Fields, Fields: alt},
			"combined":  {Type: BM25F, Fields: fields},
			"full":      {Type: BM25},
		},
		Plans: map[string]Plan{
			"default":  {Engines: []string{"best", "alternate"}, Fusion: RRF},
			"pages":    {Engines: []string{"best", "full"}, Fusion: Sum, Weights: []float64{1, 0.25}},
			"weighted": {Engines: []string{"best", "combined"}, Fusion: WeightedRRF, Weights: []float64{1, 2}},
			"best":     {Engines: []string{"best"}},
			"combined": {Engines: []string{"combined"}},
		},
	}
}

func TestBuildPagedCollection(t *testing.T) {
	docs := []Doc{
		{ID: "b", Title: "Deploy", Body: strings.Repeat("word ", 300) + "lateword"},
		{ID: "a", Title: "Deploy rollback", Body: "other"},
		{ID: "c", Title: "Draft", Body: strings.Repeat("word ", (1<<20)/5+1) + "oversized"},
	}
	headings := map[string]string{"a": "", "b": "rollback rollback", "c": "other"}
	var rows []PagedDocument
	for _, doc := range docs {
		rows = append(rows, PagedDocument{doc, map[string]string{"heading": headings[doc.ID]}})
	}
	opts := BuildOptions{AnalyserID: "simple-2", ManifestName: "site.json", Fuzzy: true, Passages: true, SkipOversizedPassages: true}
	compact := CompactOptions{Scoring: map[string]Params{"combined": {K1: 1.8, B: 0.3}}}
	files := mapWriter{}
	manifest, err := BuildPagedCollection(pagedStream(rows...), t.TempDir(), files, opts, pagedPlans(nil), compact)
	if err != nil {
		t.Fatal(err)
	}
	var projections []json.RawMessage
	if manifest.Version != 5 || manifest.DocCount != 3 || json.Unmarshal(manifest.Projections, &projections) != nil || len(projections) != 4 {
		t.Fatalf("expected three shared fields and whole documents, got %+v", manifest)
	}
	r, err := OpenLazyManifest(files.fsys(), opts.ManifestName)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	reference := mapWriter{}
	spec := pagedPlans(headings)
	if _, err = BuildCompact(docs, reference, opts, spec, compact); err != nil {
		t.Fatal(err)
	}
	baseline, err := OpenLazyManifest(reference.fsys(), opts.ManifestName)
	if err != nil {
		t.Fatal(err)
	}
	defer baseline.Close()
	expected := map[string]map[string][]Result{}
	for plan := range spec.Plans {
		expected[plan] = map[string][]Result{}
		for _, q := range []string{"deploy rollback", "roll", "rolback", "lateword", "oversized"} {
			want, err := baseline.Query(q, 10, plan)
			if err != nil || len(want) == 0 {
				t.Fatal(q, want, err)
			}
			expected[plan][q] = want
			got, err := r.Query(q, 10, plan)
			if err != nil || !reflect.DeepEqual(got, want) {
				t.Fatalf("%s / %s: got %+v, %v want %+v", plan, q, got, err, want)
			}
		}
	}
	t.Run("embedded", func(t *testing.T) {
		if _, err := exec.LookPath("node"); err != nil {
			t.Skip("requires Node for JS parity")
		}
		input, err := json.Marshal(expected)
		if err != nil {
			t.Fatal(err)
		}
		for _, site := range []mapWriter{reference, files} {
			dir := t.TempDir()
			for key, data := range site {
				if err := DirWriter(dir).Put(key, data); err != nil {
					t.Fatal(err)
				}
			}
			cmd := exec.Command("node", "testdata/paged-parity.mjs", dir, opts.ManifestName)
			cmd.Stdin = bytes.NewReader(input)
			if out, err := cmd.CombinedOutput(); err != nil {
				t.Fatalf("%v: %s", err, out)
			}
		}
	})
	if _, err = BuildCollection(docs, mapWriter{}, opts, spec); !errors.Is(err, ErrInvalid) {
		t.Fatal("v2 must reject BM25F", err)
	}
}

func TestPagedCollectionFailure(t *testing.T) {
	row := PagedDocument{Doc{ID: "a", Title: "ok"}, map[string]string{"heading": ""}}
	failed := errors.New("failed")
	sent := false
	for _, tc := range []struct {
		name string
		next func() (PagedDocument, error)
		want error
	}{
		{"duplicate", pagedStream(row, row), ErrInvalid},
		{"missing", pagedStream(PagedDocument{Doc: row.Doc}), ErrInvalid},
		{"extra", pagedStream(PagedDocument{row.Doc, map[string]string{"heading": "", "other": ""}}), ErrInvalid},
		{"oversized", pagedStream(PagedDocument{Doc{ID: "a", Body: strings.Repeat("x", 1<<20+1)}, row.Fields}), ErrLimit},
		{"frame", pagedStream(PagedDocument{Doc{ID: "big", Body: strings.Repeat("a", maxObject)}, row.Fields}), ErrLimit},
		{"writer", pagedStream(row), failed},
		{"input", func() (PagedDocument, error) {
			if sent {
				return PagedDocument{}, failed
			}
			sent = true
			return row, nil
		}, failed},
	} {
		t.Run(tc.name, func(t *testing.T) {
			dir := t.TempDir()
			writer := testSink(func(path string, b []byte) error {
				if path == "manifest.json" {
					t.Error("manifest exposed after failure")
				}
				if tc.name == "writer" {
					return failed
				}
				return nil
			})
			m, err := BuildPagedCollection(tc.next, dir, writer, BuildOptions{Passages: true}, pagedPlans(nil), CompactOptions{})
			if m != nil || !errors.Is(err, tc.want) {
				t.Fatal(m, err)
			}
			if entries, err := os.ReadDir(dir); err != nil || len(entries) > 0 {
				t.Fatal("scratch not cleaned", entries, err)
			}
		})
	}
}

func TestPagedCollectionMarkup(t *testing.T) {
	row := PagedDocument{Doc: Doc{ID: "markup", Body: strings.Repeat("<", 3<<20) + " searchable"}}
	spec := Collection{Engines: map[string]Engine{"all": {Type: BM25}}, Plans: map[string]Plan{"default": {Engines: []string{"all"}}}}
	files := mapWriter{}
	if _, err := BuildPagedCollection(pagedStream(row), t.TempDir(), files, BuildOptions{}, spec, CompactOptions{}); err != nil {
		t.Fatal(err)
	}
	reader, err := OpenLazy(files.fsys())
	if err != nil {
		t.Fatal(err)
	}
	defer reader.Close()
	if hits, err := reader.Search("searchable", 1); err != nil || len(hits) != 1 || hits[0].ID != "markup" {
		t.Fatal(hits, err)
	}
}
