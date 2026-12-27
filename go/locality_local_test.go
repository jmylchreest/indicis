//go:build indicis_local

package indicis

import (
	"context"
	"io"
	"math"
	"reflect"
	"strconv"
	"testing"
)

// Compare physical placement for one complete, single-valued projection.
// Every row has a timestamp. Real collections with missing sort keys
// or corpus-dependent scoring cannot generally rank a cover in isolation.
func BenchmarkRankedLocality(b *testing.B) {
	ctx := context.Background()
	client := NativeClient{Weights: map[string]any{"policy": map[string]any{
		"text":   map[string]any{"kind": "text", "filter": true, "project": true},
		"time":   map[string]any{"kind": "timestamp", "filter": true, "sort": true},
		"detail": map[string]any{"kind": "keyword", "project": true},
	}}}
	root, tmp := b.TempDir(), b.TempDir()
	check := func(b *testing.B, err error) {
		b.Helper()
		if err != nil {
			b.Fatal(err)
		}
	}
	check(b, ConfigurePages(ctx, root, PageLayout{Bytes: 65536, Cluster: "text"}))
	n := 0
	gen, err := client.ImportStream(ctx, root, tmp, func() (Record, error) {
		if n == 32768 {
			return Record{}, io.EOF
		}
		n++
		id := strconv.Itoa(n)
		label := "item" + id
		if n%64 == 0 {
			label = "example"
		}
		return Record{Namespace: "events", ID: id, Text: label, Fields: map[string]string{"detail": "a sample event " + id}}, nil
	})
	check(b, err)
	fields := []string{"text", "detail"}
	q := Query{Text: "example", Filter: map[string]any{"eq": []string{"text", "example"}}, Limit: 20, Select: fields}
	open := func(b *testing.B) *CollectionReader {
		r, e := OpenSnapshot(ctx, root, gen, OpenOptions{Residency: ResidencyBudgeted, Budget: 2 << 20, Workspace: 32 << 20})
		check(b, e)
		return r
	}
	scan := open(b)
	expected, _, err := scan.Search(ctx, q)
	check(b, err)
	scan.Close()
	if expected.Total != 512 {
		b.Fatal(expected.Total)
	}
	idx := SecondaryFields{Keyword: "text"}
	digest, err := BuildSecondary(ctx, root, tmp+"/index", gen, idx)
	check(b, err)
	spec := CoverFields{Label: "text", Number: "time", Select: fields}
	cover, err := BuildCompactCover(ctx, root, tmp+"/cover", gen, spec)
	check(b, err)
	for _, method := range []string{"secondary/trimmed", "secondary/warm", "cover/native", "cover/rerank"} {
		b.Run(method, func(b *testing.B) {
			r := open(b)
			defer r.Close()
			if method == "secondary/trimmed" || method == "secondary/warm" {
				check(b, r.AttachSecondary(ctx, tmp+"/index", idx, digest))
			} else {
				check(b, r.AttachCover(ctx, tmp+"/cover", spec, cover))
			}
			if method == "cover/native" {
				_, d, e := r.SearchWithDiagnostics(ctx, q)
				check(b, e)
				if d.Paged == nil || !d.Paged.Covering || d.Paged.BlocksVisited != 0 {
					b.Fatalf("expected covered search, got %+v", d.Paged)
				}
			}
			cq := CoverQuery{Label: q.Text, From: math.MinInt64, Through: math.MaxInt64, Limit: 1024, Scope: "all"}
			b.StopTimer()
			for j := -1; j < b.N; j++ {
				if method == "secondary/trimmed" {
					check(b, r.Trim(ctx))
				}
				if j == 0 {
					b.ResetTimer()
				}
				b.StartTimer()
				var got Result
				if method != "cover/rerank" {
					result, _, e := r.Search(ctx, q)
					check(b, e)
					got = result
				} else {
					page, e := r.ReadCoverColumns(ctx, cq, fields)
					check(b, e)
					rows := make([]Record, len(page.Keys))
					for k, key := range page.Keys {
						rows[k] = Record{Namespace: key.Namespace, ID: key.ID, Text: page.Columns["text"][k].Text, Fields: map[string]string{"detail": page.Columns["detail"][k].Text}}
					}
					results, e := client.Search(ctx, rows, q)
					check(b, e)
					got = results[0]
				}
				b.StopTimer()
				if !reflect.DeepEqual(got, expected) {
					b.Fatalf("result differs from scan for %s (%d matches)", method, got.Total)
				}
			}
		})
	}
}
