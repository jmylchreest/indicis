package indicis

import (
	"context"
	"fmt"
	"reflect"
	"testing"
)

func TestResidentPredicates(t *testing.T) {
	ctx := context.Background()
	c := NativeClient{Weights: map[string]any{"fields": map[string]int{"text": 1}, "policy": map[string]any{
		"text":     map[string]any{"kind": "text"},
		"language": map[string]any{"kind": "keyword", "filter": true, "aggregate": true},
		"kind":     map[string]any{"kind": "keywords", "filter": true},
		"path":     map[string]any{"kind": "keyword", "filter": true, "project": true},
		"private":  map[string]any{"kind": "keyword"},
	}}}
	var rows []Record
	for i := 0; i < 100; i++ {
		lang, path, body := "rust", "forbidden/", "SearchSymbols SearchSymbols SearchSymbols"
		if i >= 80 {
			lang, path, body = "go", "src/pkg/", "SearchSymbols"
		}
		rows = append(rows, Record{Namespace: "scope", ID: fmt.Sprint(i), Text: body, Fields: map[string]string{"language": lang, "path": path + fmt.Sprint(i), "private": "secret"}, Tags: map[string][]string{"kind": {"method", "symbol"}}})
	}
	r, err := c.Open(ctx, rows)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if err = r.Configure(ctx, ResidentOptions{Engines: []Engine{Equality, Trigram}, Budget: 8 << 20}); err != nil {
		t.Fatal(err)
	}
	for op, count := range map[string]int{"prefix": 0, "contains": 20} {
		q := Query{Text: "SearchSymbols", Limit: 10, Select: []string{"path"}, Facets: []string{"language"}, Filter: map[string]any{"all": []any{
			map[string]any{"eq": []string{"language", "go"}}, map[string]any{"eq": []string{"kind", "method"}}, map[string]any{op: []string{"path", "pkg/"}},
		}}}
		got, d, err := r.SearchWith(ctx, q, Selection{}, true)
		if err != nil {
			t.Fatal(op, err)
		}
		want, err := c.Search(ctx, rows, q)
		if err != nil || got.Total != count || !reflect.DeepEqual(got, want[0]) || d.RowsVisited != count || got.Facets["language"]["rust"] != 0 || len(got.Hits) != min(count, 10) {
			t.Fatal(op, err, d, got.Total)
		}
		for _, h := range got.Hits {
			if len(h.Fields) != 1 || h.Fields["private"] != nil {
				t.Fatal("unauthorised projection")
			}
		}
	}
	if _, _, err = r.SearchWith(ctx, Query{Filter: map[string]any{"prefix": []string{"private", "s"}}}, Selection{}, false); err != ErrInvalid {
		t.Fatal(err)
	}
}

func TestFilterCardinality(t *testing.T) {
	ctx := context.Background()
	for _, n := range []int{2, 4096} {
		rows := make([]Record, 4096)
		for i := range rows {
			text := "common"
			if i == 0 {
				text += " rare"
			}
			rows[i] = Record{Namespace: "ns", ID: fmt.Sprint(i), Text: text, Fields: map[string]string{"label": fmt.Sprint(i % n)}}
		}
		r, err := (NativeClient{}).Open(ctx, rows)
		if err != nil {
			t.Fatal(err)
		}
		defer r.Close()
		if err = r.Configure(ctx, ResidentOptions{Engines: []Engine{Trigram, Equality}, Budget: 16 << 20}); err != nil {
			t.Fatal(err)
		}
		for _, text := range []string{"common", "rare"} {
			q := Query{Text: text, Filter: map[string]any{"eq": []string{"label", "0"}}}
			got, d, err := r.SearchWith(ctx, q, Selection{}, true)
			if err != nil {
				t.Fatal(err)
			}
			want, _, err := r.SearchWith(ctx, q, Selection{Engines: []Engine{Scan}}, false)
			if err != nil || !reflect.DeepEqual(got, want) || d.FilterRows != 4096/n {
				t.Fatal(err, d)
			}
			if n == 2 && text == "rare" && d.LexicalFirstChunks != 1 || n == 4096 && text == "common" && d.FilterFirstChunks != 1 {
				t.Fatal(d)
			}
			t.Logf("labels=%d query=%s bytes=%d predicate=%d estimate=%d visited=%d strategy=%s", n, text, d.IndexBytes, d.FilterRows, d.EstimatedRows, d.RowsVisited, d.Strategy)
		}
	}
}
