package indicis

import (
	"context"
	"fmt"
	"io"
	"reflect"
	"slices"
	"strconv"
	"testing"
	"time"
)

// BenchmarkPagedFields reproduces #246 with a literal identifier and a copy
// analysed by simple-1. Run from go with -run '^$' -bench '^BenchmarkPagedFields$'
// -benchtime=30x -benchmem. Each case warms its own reader before sampling.
func BenchmarkPagedFields(b *testing.B) {
	ctx := context.Background()
	client := NativeClient{Weights: map[string]any{
		"fields": map[string]int{"text": 4, "name": 1},
		"policy": map[string]any{
			"text": map[string]any{"kind": "text", "filter": true},
			"name": map[string]any{"kind": "text", "analyzer": "simple-1"},
		},
	}}
	const hits = 58
	rows := make([]Record, 34121)
	for i := range rows {
		id := strconv.Itoa(i + 1)
		name := "ResolveSymbol" + id
		if i < hits {
			name = "quartz route"
		} else if i < hits+12 {
			name = "quarts route"
		} else if (i+1)%(len(rows)/hits) == 0 {
			name = "GetHTTPClient"
		}
		rows[i] = Record{Namespace: "symbols", ID: id, Text: name, Fields: map[string]string{"name": name}}
	}
	dir := b.TempDir()
	if err := ConfigureCompactColumns(ctx, dir, true); err != nil {
		b.Fatal(err)
	}
	next := 0
	gen, err := client.ImportStream(ctx, dir, b.TempDir(), func() (Record, error) {
		if next == len(rows) {
			return Record{}, io.EOF
		}
		next++
		return rows[next-1], nil
	})
	if err != nil {
		b.Fatal(err)
	}
	writer, err := OpenWriter(ctx, dir)
	if err != nil {
		b.Fatal(err)
	}
	stats, err := writer.PublishPostings(ctx, gen)
	writer.Close()
	if err != nil {
		b.Fatal(err)
	}
	quartz := map[string]any{"contains": []string{"text", "quartz"}}
	both := map[string]any{"all": []any{quartz, map[string]any{"contains": []string{"text", "route"}}}}
	const alternatives = `"quartz" | "route"`
	for _, tc := range []struct {
		name  string
		query Query
		total int
	}{
		{"required-fuzzy", Query{Text: "quartz", Fuzzy: true, Filter: quartz, Limit: hits}, hits},
		{"complement-fuzzy", Query{Text: "quartz", Fuzzy: true, Filter: map[string]any{"not": quartz}, Limit: hits}, 12},
		{"required-syntax", Query{Text: alternatives, Syntax: true, Filter: both, Limit: hits}, hits},
		{"complement-syntax", Query{Text: alternatives, Syntax: true, Filter: map[string]any{"not": both}, Limit: hits}, 12},
		{"hit", Query{Text: "GetHTTPClient", Limit: hits}, hits},
		{"miss", Query{Text: "GetQuartzRoute", Limit: hits}, 0},
		{"fuzzy", Query{Text: "GetHTTPClienx", Fuzzy: true, Limit: hits}, hits},
		// The other records share the whole prefix and some have the
		// requested suffix. No individual gram proves a match.
		{"shared-hit", Query{Text: "ResolveSymbol9999", Limit: hits}, 1},
		{"shared-miss", Query{Text: "ResolveSymbol99999", Limit: hits}, 0},
	} {
		oracle, err := client.Search(ctx, rows, tc.query)
		if err != nil || len(oracle) != 1 || oracle[0].Total != tc.total || len(oracle[0].Hits) != tc.total {
			b.Fatalf("unexpected reference for %s, want %d results: %v", tc.name, tc.total, err)
		}
		for _, mib := range []uint64{8, 32} {
			b.Run(fmt.Sprintf("%s/%dMiB", tc.name, mib), func(b *testing.B) {
				r, err := OpenSnapshot(ctx, dir, stats.Generation, OpenOptions{Residency: ResidencyBudgeted, Budget: mib << 20})
				if err != nil {
					b.Fatal(err)
				}
				defer r.Close()
				got, diag, err := r.SearchWithDiagnostics(ctx, tc.query)
				if err != nil || diag.Paged == nil || !reflect.DeepEqual(got, oracle[0]) {
					b.Fatalf("warmup differs from reference, got %d results: %v", got.Total, err)
				}
				cold := diag.Paged
				if cold.Published == 0 {
					b.Fatal("snapshot has no published postings")
				}
				samples := make([]int64, min(b.N, 50000))
				var examined, decoded, reads, used, candidates uint64
				b.ResetTimer()
				for i := 0; i < b.N; i++ {
					start := time.Now()
					got, diag, err = r.SearchWithDiagnostics(ctx, tc.query)
					samples[i%len(samples)] = time.Since(start).Nanoseconds()
					if err != nil || diag.Paged == nil || got.Total != tc.total {
						b.Fatalf("got %d results, want %d: %v", got.Total, tc.total, err)
					}
					d := diag.Paged
					examined += d.RowsExamined
					decoded += d.Decoded
					reads += d.PostingReads
					used += d.Used
					candidates += d.Candidates
				}
				b.StopTimer()
				if !reflect.DeepEqual(got, oracle[0]) {
					b.Fatal("warm result differs from reference")
				}
				d := diag.Paged
				b.Logf("published=%d fallback=%q first query decoded=%d bytes, posting reads=%d", d.Published, d.Fallback, cold.Decoded, cold.PostingReads)
				slices.Sort(samples)
				b.ReportMetric(float64(samples[(len(samples)-1)/2]), "p50-ns")
				b.ReportMetric(float64(samples[(len(samples)*95-1)/100]), "p95-ns")
				b.ReportMetric(float64(examined)/float64(b.N), "rows/op")
				b.ReportMetric(float64(decoded)/float64(b.N), "decoded-B/op")
				b.ReportMetric(float64(reads)/float64(b.N), "posting-reads/op")
				b.ReportMetric(float64(used)/float64(b.N), "posting-buckets/op")
				b.ReportMetric(float64(candidates)/float64(b.N), "candidates/op")
				b.ReportMetric(float64(d.PrimaryBytes), "primary-B")
				b.ReportMetric(float64(d.AuxiliaryBytes), "auxiliary-B")
			})
		}
	}
}
