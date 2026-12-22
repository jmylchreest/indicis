package indicis

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"reflect"
	"strings"
	"testing"
)

func TestExplanation(t *testing.T) {
	rows := []Record{
		{Namespace: "code", ID: "a", Text: "SearchSymbols", Vectors: map[string][]float32{"v": {1}}},
		{Namespace: "code", ID: "b", Text: "SearchSymbolsAlt", Vectors: map[string][]float32{"v": {2}}},
	}
	q := Query{Text: "SearchSymbols", Vector: &Vector{Field: "v", Metric: "dot", Values: []float32{1}}}
	with := q
	with.Explain = true
	ctx := context.Background()
	r, err := (NativeClient{}).Open(ctx, rows)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	got, err := r.Search(ctx, q, with)
	if err != nil {
		t.Fatal(err)
	}
	for i, hit := range got[1].Hits {
		e := hit.Explanation
		if e == nil || e.Transform != "reciprocal_rank" || e.LexicalRank != i+1 || e.VectorRank != 2-i || e.Lexical+e.Vector+e.Context != hit.Score {
			t.Fatal(hit, e)
		}
		got[1].Hits[i].Explanation = nil
	}
	if !reflect.DeepEqual(got[0], got[1]) {
		t.Fatal(got)
	}
	with.Limit = 129
	if _, err := r.Search(ctx, with); !errors.Is(err, ErrLimit) {
		t.Fatal(err)
	}
}

func TestExplanationFieldBound(t *testing.T) {
	fields := map[string]string{}
	weights := map[string]float64{}
	var terms []string
	for i := range 20 {
		key := fmt.Sprintf("key%02d", i)
		value := fmt.Sprintf("private%02d", i)
		fields[key] = value
		weights[key] = 1
		terms = append(terms, value)
	}
	c := NativeClient{Weights: map[string]any{"fields": weights}}
	got, err := c.Search(context.Background(), []Record{{Namespace: "code", ID: "a", Text: "x", Fields: fields}}, Query{Text: strings.Join(terms, " "), Explain: true})
	if err != nil {
		t.Fatal(err)
	}
	e := got[0].Hits[0].Explanation
	if e == nil || len(e.Fields) != 8 || !e.Truncated {
		t.Fatal(e)
	}
	b, err := json.Marshal(e)
	if err != nil || strings.Contains(string(b), "private") {
		t.Fatal(err)
	}
}

func BenchmarkHitExplanation(b *testing.B) {
	ctx := context.Background()
	resident, err := (NativeClient{}).Open(ctx, symbolRows(5164))
	if err != nil {
		b.Fatal(err)
	}
	defer resident.Close()
	for _, enabled := range []bool{false, true} {
		b.Run(fmt.Sprint(enabled), func(b *testing.B) {
			q := Query{Text: "Client", Limit: 20, Explain: enabled}
			for i := 0; i < b.N; i++ {
				if _, err := resident.Search(ctx, q); err != nil {
					b.Fatal(err)
				}
			}
		})
	}
}
