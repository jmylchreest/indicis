package indicis

import (
	"context"
	"errors"
	"fmt"
	"reflect"
	"strings"
	"sync"
	"testing"
)

func symbolRows(n int) []Record {
	rows := make([]Record, n)
	for i := range rows {
		name := fmt.Sprintf("GetHTTPClient%05d", i)
		rows[i] = Record{Namespace: "symbols", ID: fmt.Sprint(i), Text: name, Fields: map[string]string{"signature": "func " + name + "(ctx Context)", "doc": fmt.Sprintf("Look up service%03d and return its configuration.", i%101), "language": "go"}}
	}
	return rows
}
func symbolClient(analysed bool) NativeClient {
	policy := map[string]any{}
	for _, f := range []string{"text", "signature", "doc"} {
		rule := map[string]any{"kind": "text", "highlight": true}
		if analysed {
			rule["analyzer"] = "identifier-1"
		}
		policy[f] = rule
	}
	policy["language"] = map[string]any{"kind": "keyword", "filter": true, "aggregate": true}
	return NativeClient{Weights: map[string]any{"fields": map[string]float64{"text": 4, "signature": 2, "doc": 1}, "policy": policy}}
}

func TestResidentPlans(t *testing.T) {
	ctx := context.Background()
	caps, err := Capabilities()
	if err != nil || len(caps) != 4 || caps[0].Engine != Scan || !caps[1].Exact {
		t.Fatal(caps, err)
	}
	rows := symbolRows(200)
	q := Query{Text: "HTTPClient service001", Highlight: true, Filter: map[string]any{"eq": []string{"language", "go"}}, Facets: []string{"language"}}
	c := symbolClient(true)
	want, err := c.Search(ctx, rows, q)
	if err != nil || want[0].Total == 0 {
		t.Fatal(want, err)
	}
	for _, transport := range []Transport{ChunkedJSON, BinaryV1} {
		r, load, err := c.OpenChunked(ctx, rows, transport)
		if err != nil || load.Frames != 1 || load.Bytes == 0 {
			t.Fatal(load, err)
		}
		defer r.Close()
		options := ResidentOptions{Engines: []Engine{Equality, Trigram}, Prepare: true, Budget: 8 << 20}
		if err = r.Configure(ctx, options); err != nil {
			t.Fatal(err)
		}
		for _, union := range []bool{false, true} {
			got, d, err := r.SearchWith(ctx, q, Selection{Engines: options.Engines, Union: union}, true)
			if err != nil || !reflect.DeepEqual(got, want[0]) || d == nil || d.FieldsTokenised != 0 || d.PreparedFields == 0 || d.PostingsRead == 0 || d.RecordsMaterialised != 0 || d.HitsReturned == 0 || d.CallNS < d.CopyNS {
				t.Fatal(got, d, err)
			}
		}
		if _, _, err = r.SearchWith(ctx, Query{Text: "x"}, Selection{Engines: []Engine{Trigram}}, false); !errors.Is(err, ErrUnavailable) {
			t.Fatal(err)
		}
		var wg sync.WaitGroup
		for i := 0; i < 4; i++ {
			wg.Add(1)
			go func() {
				defer wg.Done()
				for j := 0; j < 8; j++ {
					got, err := r.Search(ctx, q)
					if err != nil || !reflect.DeepEqual(got, want) {
						t.Errorf("snapshot mismatch %v", err)
						return
					}
				}
			}()
		}
		if err = r.Configure(ctx, ResidentOptions{}); err != nil {
			t.Fatal(err)
		}
		wg.Wait()
		r.Close()
		if _, _, err = r.SearchWith(ctx, q, Selection{}, false); !errors.Is(err, ErrClosed) {
			t.Fatal(err)
		}
	}
}

func TestChunkedErrors(t *testing.T) {
	c := NativeClient{}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if r, _, err := c.OpenChunked(ctx, nil, ChunkedJSON); r != nil || !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
	for _, format := range []Transport{ChunkedJSON, BinaryV1} {
		for _, row := range []Record{{Namespace: "x", ID: "i", Text: "\xff"}, {Namespace: "missing id"}} {
			if r, _, err := c.OpenChunked(context.Background(), []Record{row}, format); r != nil || !errors.Is(err, ErrInvalid) {
				t.Fatal(err)
			}
		}
	}
}

func TestChunkedLarge(t *testing.T) {
	if testing.Short() {
		t.Skip("large transport")
	}
	rows := make([]Record, 130)
	payload := strings.Repeat("x", 512<<10)
	for i := range rows {
		rows[i] = Record{Namespace: "large", ID: fmt.Sprint(i), Text: "ready", Fields: map[string]string{"payload": payload}}
	}
	ctx := context.Background()
	r, stats, err := (NativeClient{}).OpenChunked(ctx, rows, ChunkedJSON)
	if err != nil || stats.Bytes <= 64<<20 || stats.Frames < 2 {
		t.Fatal(stats, err)
	}
	defer r.Close()
	got, err := r.Search(ctx, Query{Text: "ready", Limit: 1})
	if err != nil || got[0].Total != len(rows) {
		t.Fatal(got, err)
	}
}

func TestExplainCollections(t *testing.T) {
	ctx := context.Background()
	rows := symbolRows(8)
	a, err := symbolClient(false).Open(ctx, rows)
	if err != nil {
		t.Fatal(err)
	}
	defer a.Close()
	b, err := symbolClient(false).Open(ctx, rows)
	if err != nil {
		t.Fatal(err)
	}
	defer b.Close()
	q := Query{Text: "00002"}
	if err = a.Configure(ctx, ResidentOptions{Engines: []Engine{Trigram}, Budget: 1 << 20}); err != nil {
		t.Fatal(err)
	}
	for r, want := range map[*Resident]Engine{a: Trigram, b: Scan} {
		d, err := r.Explain(ctx, q, Selection{})
		if err != nil || len(d.Engines) != 1 || d.Engines[0] != want || d.RowsVisited != 0 {
			t.Fatal(d, err)
		}
		if want == Trigram && (d.Strategy != "sparse" || d.EstimatedRows != 1 || d.MaskPositionsExamined != 0) {
			t.Fatal(d)
		}
		d.Generation++
		if _, _, err = r.SearchWith(ctx, q, Selection{Generation: &d.Generation}, false); !errors.Is(err, ErrStaleGeneration) {
			t.Fatal(err)
		}
	}
}

func TestChunkedResultsOutliveClose(t *testing.T) {
	ctx := context.Background()
	for _, format := range []Transport{ChunkedJSON, BinaryV1} {
		rows := []Record{
			{Namespace: "n", ID: "a", Text: "before"},
			{Namespace: "n", ID: "a", Text: "after", Time: -3, Tags: map[string][]string{"k": {"a", "b"}}},
		}
		r, _, err := (NativeClient{}).OpenChunked(ctx, rows, format)
		if err != nil {
			t.Fatal(err)
		}
		q := Query{Text: "after", Filter: map[string]any{"eq": []string{"k", "b"}}, Highlight: true}
		got, d, err := r.SearchWith(ctx, q, Selection{}, false)
		r.Close()
		if err != nil || d != nil || got.Total != 1 || got.Hits[0].ID != "a" || len(got.Hits[0].Spans) == 0 {
			t.Fatal(got, d, err)
		}
	}
}

func TestTermAndFieldPlans(t *testing.T) {
	ctx := context.Background()
	r, err := symbolClient(true).Open(ctx, symbolRows(200))
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if err = r.Configure(ctx, ResidentOptions{Engines: []Engine{Terms, Trigram}, TrigramFields: []string{"text", "signature"}, Budget: 8 << 20}); err != nil {
		t.Fatal(err)
	}
	for _, text := range []string{"service001", "HTTPClient", "service001 Client"} {
		q := Query{Text: text}
		want, _, err := r.SearchWith(ctx, q, Selection{Engines: []Engine{Scan}}, false)
		if err != nil {
			t.Fatal(err)
		}
		for _, e := range []Engine{Terms, Trigram} {
			got, _, err := r.SearchWith(ctx, q, Selection{Engines: []Engine{e}}, true)
			if err != nil || !reflect.DeepEqual(got, want) {
				t.Fatal(text, e, err)
			}
		}
	}
}

func TestTypedNilFilter(t *testing.T) {
	ctx := context.Background()
	rows := symbolRows(5)
	c := symbolClient(true)
	r, err := c.Open(ctx, rows)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	qs := []Query{{Text: "GetHTTPClient"}, {Text: "GetHTTPClient", Filter: map[string]any(nil)}}
	results, err := r.Search(ctx, qs...)
	if err != nil || len(results) != 2 || len(results[0].Hits) == 0 || !reflect.DeepEqual(results[0], results[1]) {
		t.Fatal(results, err)
	}
	if qs[1].Filter == nil {
		t.Fatal("modified caller's query")
	}
	if _, err = r.Explain(ctx, qs[1], Selection{}); err != nil {
		t.Fatal(err)
	}
	if _, _, err = r.SearchWith(ctx, qs[1], Selection{}, true); err != nil {
		t.Fatal(err)
	}
	if _, err = c.Search(ctx, rows, qs...); err != nil {
		t.Fatal(err)
	}
	if _, err = r.Search(ctx, Query{Text: "GetHTTPClient", Filter: map[string]any{}}); !errors.Is(err, ErrInvalid) {
		t.Fatal(err)
	}
}

func TestResidentIndexedFuzzyAndOR(t *testing.T) {
	ctx := context.Background()
	rows := symbolRows(512)
	rows[0].Text = "antigravity plugin_data"
	rows[1].Text = "observability"
	r, err := symbolClient(true).Open(ctx, rows)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if err := r.Configure(ctx, ResidentOptions{Budget: 32 << 20, Engines: []Engine{Terms, Trigram}, Prepare: true}); err != nil {
		t.Fatal(err)
	}
	for _, q := range []Query{{Text: "antigravtiy plugin_data", Fuzzy: true}, {Text: `"antigravity" | "observability"`, Syntax: true}} {
		want, _, err := r.SearchWith(ctx, q, Selection{Engines: []Engine{Scan}}, false)
		if err != nil || len(want.Hits) == 0 {
			t.Fatal(err, want)
		}
		got, d, err := r.SearchWith(ctx, q, Selection{}, true)
		if err != nil || !reflect.DeepEqual(got, want) || d.RowsVisited >= len(rows) {
			t.Fatal(q, err, d, got)
		}
	}
}
