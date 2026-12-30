//go:build indicis_local

// SPDX-License-Identifier: MIT
package search

import (
	"errors"
	"reflect"
	"strings"
	"testing"
)

type compactQueryFn func([]Doc, BuildOptions, Collection, CompactOptions, string, int, string) ([]Result, error)

func publishedQuery(docs []Doc, opts BuildOptions, collection Collection, compact CompactOptions, query string, limit int, plan string) ([]Result, error) {
	files := objects{}
	if _, err := BuildCompact(docs, files, opts, collection, compact); err != nil {
		return nil, err
	}
	r, err := OpenBudgetedSource(func(path string) ([]byte, error) { return files[path], nil }, opts.withDefaults().ManifestName, 0)
	if err != nil {
		return nil, err
	}
	defer r.Close()
	return r.Query(query, limit, plan)
}

func TestQueryCompact(t *testing.T) {
	docs := []Doc{
		{ID: "b", Title: "Wiki", Body: "orbit wikilinks", URL: "/b", Meta: map[string]string{"kind": "page"}},
		{ID: "a", Title: "Orbit", Body: strings.Repeat("word ", 400) + "lateword", URL: "/a", Meta: map[string]string{"kind": "note"}},
	}
	opts := BuildOptions{Passages: true, Fuzzy: true, ManifestName: "site.json", BM25: Params{K1: 1.8, B: 0.1}}
	spec := fieldCollection()
	spec.Equality = []string{"kind"}
	spec.Engines["plain"] = Engine{Type: BM25}
	spec.Engines["freq"] = Engine{Type: BM25F, Fields: spec.Engines["parts"].Fields}
	spec.Plans["freq"] = Plan{Engines: []string{"freq"}}
	spec.Plans["both"] = Plan{Engines: []string{"parts", "plain"}, Fusion: Sum, Weights: []float64{1, 2}}
	for _, threshold := range []uint32{0, 1} {
		compact := CompactOptions{InlineBytes: threshold, Scoring: map[string]Params{"parts": {K1: 2, B: 0.4}}}
		for _, tc := range []struct {
			q, plan     string
			limit, hits int
		}{
			{"orbit", "default", 0, 2}, {"orbit", "freq", 2, 2}, {"orb", "both", -1, 2}, {"orbit", "both", 1, 1},
			{"wikilnk", "both", 2, 1}, {"lateword", "default", 1, 1}, {"absent", "default", 1, 0},
		} {
			want, err := publishedQuery(docs, opts, spec, compact, tc.q, tc.limit, tc.plan)
			if err != nil || len(want) != tc.hits {
				t.Fatalf("reference for %+v: %v, %v", tc, want, err)
			}
			got, err := QueryCompact(docs, opts, spec, compact, tc.q, tc.limit, tc.plan)
			if err != nil || !reflect.DeepEqual(got, want) {
				t.Fatalf("inline=%d %+v: got %+v, %v, want %+v", threshold, tc, got, err, want)
			}
		}
	}
}

func TestQueryCompactErrors(t *testing.T) {
	docs := []Doc{{ID: "a"}, {ID: "b"}}
	spec := fieldCollection()
	for _, tc := range []struct {
		docs    []Doc
		opts    BuildOptions
		q, plan string
		want    error
	}{
		{docs, BuildOptions{}, "orbit", "missing", ErrInvalid},
		{docs, BuildOptions{}, "\xff", "default", ErrInvalid},
		{docs, BuildOptions{}, strings.Repeat("x", 4097), "default", ErrLimit},
		{docs, BuildOptions{}, strings.Repeat("x", 129), "default", ErrLimit},
		{docs, BuildOptions{}, strings.Repeat("term ", 65), "default", ErrLimit},
		{docs, BuildOptions{Analyser: strings.Fields}, "orbit", "default", ErrInvalid},
		{[]Doc{{ID: "a"}, {ID: "a"}}, BuildOptions{}, "orbit", "default", ErrInvalid},
		{[]Doc{{ID: "\xff"}}, BuildOptions{}, "orbit", "default", ErrInvalid},
		{[]Doc{{ID: "a", Body: strings.Repeat("x", 1<<20+1)}}, BuildOptions{Passages: true}, "orbit", "default", ErrLimit},
	} {
		for _, fn := range []compactQueryFn{publishedQuery, QueryCompact} {
			got, err := fn(tc.docs, tc.opts, spec, CompactOptions{}, tc.q, 0, tc.plan)
			if got != nil || !errors.Is(err, tc.want) {
				t.Fatalf("plan %q, query %.20q: got %v, %v, want %v", tc.plan, tc.q, got, err, tc.want)
			}
		}
	}
	// A failed plan or query must not leave state for the next call.
	got, err := QueryCompact(docs, BuildOptions{}, spec, CompactOptions{}, "orbit", 0, "default")
	if err != nil || len(got) != 1 || got[0].ID != "a" {
		t.Fatal(got, err)
	}
}

func compactQueryBenchmark(t testing.TB) func(compactQueryFn) ([]Result, error) {
	docs := publicationPages(t)
	opts := BuildOptions{Fuzzy: true, Passages: true, SkipOversizedPassages: true}
	spec := Collection{
		Engines: map[string]Engine{"plain": {Type: BM25}, "weighted": titleWeight(4)},
		Plans:   map[string]Plan{"default": {Engines: []string{"plain", "weighted"}, Fusion: RRF}},
	}
	compact := CompactOptions{Scoring: map[string]Params{"weighted": {K1: 2, B: 0.3}}}
	return func(query compactQueryFn) ([]Result, error) {
		return query(docs, opts, spec, compact, "deploy rollback", 10, "default")
	}
}

func TestQueryCompactBenchmarkParity(t *testing.T) {
	run := compactQueryBenchmark(t)
	want, err := run(publishedQuery)
	if err != nil {
		t.Fatal(err)
	}
	got, err := run(QueryCompact)
	if err != nil || !reflect.DeepEqual(got, want) {
		t.Fatalf("one-shot results differ from the published benchmark: got %+v, %v, want %+v", got, err, want)
	}
}

func BenchmarkQueryCompact(b *testing.B) {
	run := compactQueryBenchmark(b)
	for _, tc := range []struct {
		name  string
		query compactQueryFn
	}{
		{"Published", publishedQuery}, {"OneShot", QueryCompact},
	} {
		b.Run(tc.name, func(b *testing.B) {
			b.ReportAllocs()
			for i := 0; i < b.N; i++ {
				_, err := run(tc.query)
				if err != nil {
					b.Fatal(err)
				}
			}
		})
	}
}
