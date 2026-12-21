package indicis

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"slices"
	"strconv"
	"testing"
)

func TestSubsequenceRanking(t *testing.T) {
	var cases []struct {
		Q           string
		Names, Want []string
		First       [][2]int
	}
	b, err := os.ReadFile("testdata/subsequence.json")
	if err != nil {
		t.Fatal(err)
	}
	if err = json.Unmarshal(b, &cases); err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	for _, tc := range cases {
		var rows []Record
		for i, name := range tc.Names {
			rows = append(rows, Record{ID: strconv.Itoa(i), Namespace: "n", Text: name})
		}
		q := Query{Text: tc.Q, Subsequence: true, Highlight: true}
		c := NativeClient{}
		got, err := c.Search(ctx, rows, q)
		if err != nil {
			t.Fatal(tc.Q, err)
		}
		var ids []string
		for _, hit := range got[0].Hits {
			ids = append(ids, hit.ID)
			i, err := strconv.Atoi(hit.ID)
			if err != nil || !Subsequence(tc.Q).MayMatch(tc.Names[i]) {
				t.Fatal("pruned", hit.ID)
			}
		}
		if !slices.Equal(ids, tc.Want) {
			t.Fatal(tc.Q, ids, tc.Want)
		}
		if len(ids) > 0 {
			var spans [][2]int
			for _, s := range got[0].Hits[0].Spans {
				spans = append(spans, [2]int{s.Start, s.End})
			}
			if !slices.Equal(spans, tc.First) {
				t.Fatal(tc.Q, spans)
			}
		}
		cancelled, cancel := context.WithCancel(ctx)
		cancel()
		if results, err := c.Search(cancelled, rows, q); results != nil || !errors.Is(err, context.Canceled) {
			t.Fatal(results, err)
		}
	}
}

func TestSubsequencePlans(t *testing.T) {
	ctx := context.Background()
	rows := []Record{{Namespace: "n", ID: "1", Text: "GetContainingSymbol"}}
	resident, err := (NativeClient{}).Open(ctx, rows)
	if err != nil {
		t.Fatal(err)
	}
	defer resident.Close()
	q := Query{Text: "GCS", Subsequence: true, Explain: true}
	for _, enabled := range []bool{false, true} {
		if enabled {
			if err := resident.Configure(ctx, ResidentOptions{Engines: []Engine{Trigram, Terms}, Budget: 1 << 20}); err != nil {
				t.Fatal(err)
			}
		}
		results, err := resident.Search(ctx, q, Query{Text: "GCS"})
		if err != nil || results[0].Total != 1 || results[1].Total != 0 {
			t.Fatal(results, err)
		}
		if e := results[0].Hits[0].Explanation; e == nil || !slices.Equal(e.Fields, []string{"text"}) {
			t.Fatal(e)
		}
	}
	for _, engine := range []Engine{Trigram, Terms} {
		if _, _, err := resident.SearchWith(ctx, q, Selection{Engines: []Engine{engine}}, false); !errors.Is(err, ErrUnavailable) {
			t.Fatal(engine, err)
		}
	}
	for _, bad := range []Query{{Subsequence: true}, {Subsequence: true, Text: "GCS", Syntax: true}, {Subsequence: true, Text: "GCS", Fuzzy: true}, {Subsequence: true, Text: "GCS", Analyser: "identifier-1"}} {
		if _, err := resident.Search(ctx, bad); !errors.Is(err, ErrInvalid) {
			t.Fatal(bad, err)
		}
	}
	if Subsequence("tt").MayMatch("t") || Subsequence("cs").MayMatch("sc") || !Subsequence("a").MayMatch("λ") {
		t.Fatal("candidate contract")
	}
}

func BenchmarkAbbreviations(b *testing.B) {
	ctx := context.Background()
	rows := symbolRows(5160)
	for _, name := range []string{"GetContainingSymbol", "GatewayCachingServer", "APIListFindings", "AccessLogFormatter"} {
		rows = append(rows, Record{Namespace: "n", ID: name, Text: name})
	}
	resident, err := (NativeClient{}).Open(ctx, rows)
	if err != nil {
		b.Fatal(err)
	}
	defer resident.Close()
	for _, profile := range []string{"literal", "prefix", "subsequence"} {
		b.Run(profile, func(b *testing.B) {
			queries := []Query{{Text: "GCS", Limit: 10}, {Text: "ALF", Limit: 10}}
			for i := range queries {
				if profile == "prefix" {
					queries[i].Analyser = "identifier-1"
				}
				queries[i].Subsequence = profile == "subsequence"
			}
			var mrr float64
			for j, want := range []string{"GetContainingSymbol", "APIListFindings"} {
				results, err := resident.Search(ctx, queries[j])
				if err != nil {
					b.Fatal(err)
				}
				for i, h := range results[0].Hits {
					if h.ID == want {
						mrr += 0.5 / float64(i+1)
						break
					}
				}
			}
			b.ResetTimer()
			for i := 0; i < b.N; i++ {
				if _, err := resident.Search(ctx, queries[i%2]); err != nil {
					b.Fatal(err)
				}
			}
			b.ReportMetric(mrr, "MRR@10")
		})
	}
}
