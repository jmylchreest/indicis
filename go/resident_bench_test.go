package indicis

import (
	"context"
	"fmt"
	"reflect"
	"slices"
	"testing"
	"time"
)

func BenchmarkResidentSymbols(b *testing.B) {
	ctx := context.Background()
	rows := symbolRows(5164)
	for _, analysed := range []bool{false, true} {
		c := symbolClient(analysed)
		r, err := c.Open(ctx, rows)
		if err != nil {
			b.Fatal(err)
		}
		defer r.Close()
		for _, text := range []string{"GetHTTPClient01234", "NoSuchSymbol"} {
			b.Run(fmt.Sprintf("analysed=%t/%s", analysed, text), func(b *testing.B) {
				for i := 0; i < b.N; i++ {
					if _, err := r.Search(ctx, Query{Text: text, Limit: 20}); err != nil {
						b.Fatal(err)
					}
				}
			})
		}
	}
}

func BenchmarkResidentPlans(b *testing.B) {
	ctx := context.Background()
	rows := symbolRows(5164)
	for _, profile := range []string{"name", "recent", "weighted", "analysed"} {
		c := NativeClient{}
		if profile == "weighted" || profile == "analysed" {
			c = symbolClient(profile == "analysed")
		}
		r, err := c.Open(ctx, rows)
		if err != nil {
			b.Fatal(err)
		}
		if err = r.Configure(ctx, ResidentOptions{Engines: []Engine{Trigram}, Prepare: profile == "analysed", Budget: 64 << 20}); err != nil {
			b.Fatal(err)
		}
		for _, text := range []string{"GetHTTPClient01234", "NoSuchSymbol", "Client"} {
			q := Query{Text: text, Limit: 20}
			if profile == "recent" {
				q.Order = "recent"
			}
			scan := Selection{Engines: []Engine{Scan}}
			oracle, _, err := r.SearchWith(ctx, q, scan, false)
			if err != nil {
				b.Fatal(err)
			}
			actual, d, err := r.SearchWith(ctx, q, Selection{}, true)
			if err != nil || !reflect.DeepEqual(actual, oracle) {
				b.Fatalf("oracle mismatch %s %s %v", profile, text, err)
			}
			for _, mode := range []string{"scan", "auto", "diagnostics"} {
				b.Run(profile+"/"+text+"/"+mode, func(b *testing.B) {
					var s Selection
					if mode == "scan" {
						s = scan
					}
					samples := make([]int64, min(b.N, 50000))
					b.ResetTimer()
					for i := 0; i < b.N; i++ {
						start := time.Now()
						if _, _, err := r.SearchWith(ctx, q, s, mode == "diagnostics"); err != nil {
							b.Fatal(err)
						}
						samples[i%len(samples)] = time.Since(start).Nanoseconds()
					}
					b.StopTimer()
					slices.Sort(samples)
					b.ReportMetric(float64(len(samples)), "samples")
					b.ReportMetric(float64(samples[(len(samples)-1)/2]), "p50-ns")
					b.ReportMetric(float64(samples[(len(samples)*95-1)/100]), "p95-ns")
					if mode != "scan" {
						b.ReportMetric(float64(d.RowsVisited), "visited")
					}
					b.ReportMetric(float64(d.IndexBytes), "index-B")
				})
			}
		}
		r.Close()
	}
}

func BenchmarkResidentLoad(b *testing.B) {
	for _, format := range []Transport{ChunkedJSON, BinaryV1} {
		b.Run([]string{"json", "binary"}[format], func(b *testing.B) {
			rows := symbolRows(5164)
			c := symbolClient(true)
			ctx := context.Background()
			var marshal, copyNS, decode, build int64
			b.ResetTimer()
			for i := 0; i < b.N; i++ {
				r, d, err := c.OpenChunked(ctx, rows, format)
				if err != nil {
					b.Fatal(err)
				}
				r.Close()
				marshal += d.MarshalNS
				copyNS += d.CopyNS
				decode += int64(d.DecodeNS)
				build += int64(d.BuildNS)
				b.SetBytes(int64(d.Bytes))
			}
			b.ReportMetric(float64(marshal)/float64(b.N), "marshal-ns")
			b.ReportMetric(float64(copyNS)/float64(b.N), "copy-ns")
			b.ReportMetric(float64(decode)/float64(b.N), "decode-ns")
			b.ReportMetric(float64(build)/float64(b.N), "build-ns")
		})
	}
}

func BenchmarkResidentPrepare(b *testing.B) {
	ctx := context.Background()
	r, err := symbolClient(true).Open(ctx, symbolRows(5164))
	if err != nil {
		b.Fatal(err)
	}
	defer r.Close()
	options := ResidentOptions{Engines: []Engine{Trigram}, Prepare: true, Budget: 64 << 20}
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if err := r.Configure(ctx, options); err != nil {
			b.Fatal(err)
		}
		b.StopTimer()
		if err := r.Configure(ctx, ResidentOptions{}); err != nil {
			b.Fatal(err)
		}
		b.StartTimer()
	}
}

func BenchmarkResidentResponse(b *testing.B) {
	ctx := context.Background()
	rows := symbolRows(5164)
	for _, format := range []Transport{ChunkedJSON, BinaryV1} {
		b.Run([]string{"json", "binary"}[format], func(b *testing.B) {
			r, _, err := symbolClient(false).OpenChunked(ctx, rows, format)
			if err != nil {
				b.Fatal(err)
			}
			defer r.Close()
			if err = r.Configure(ctx, ResidentOptions{Engines: []Engine{Trigram}, Budget: 64 << 20}); err != nil {
				b.Fatal(err)
			}
			q := Query{Text: "service001", Limit: 20}
			var marshal, copyNS, encode, decode int64
			b.ResetTimer()
			for i := 0; i < b.N; i++ {
				result, d, err := r.SearchWith(ctx, q, Selection{}, true)
				if err != nil || len(result.Hits) != 20 {
					b.Fatal(err)
				}
				marshal += d.MarshalNS
				copyNS += d.CopyNS
				encode += int64(d.EncodeNS)
				decode += d.UnmarshalNS
			}
			b.ReportMetric(float64(marshal)/float64(b.N), "marshal-ns")
			b.ReportMetric(float64(copyNS)/float64(b.N), "copy-ns")
			b.ReportMetric(float64(encode)/float64(b.N), "encode-ns")
			b.ReportMetric(float64(decode)/float64(b.N), "unmarshal-ns")
		})
	}
}

// Keep the rare hit count fixed and spread common hits across chunks.
func BenchmarkAdaptiveResident(b *testing.B) {
	ctx := context.Background()
	for _, n := range []int{1024, 8192, 32768} {
		rows := symbolRows(n)
		rows[0].Text += " zqx"
		for i := 0; i < n; i += 2 {
			rows[i].Text += " medium"
		}
		r, err := symbolClient(false).Open(ctx, rows)
		if err != nil {
			b.Fatal(err)
		}
		if err = r.Configure(ctx, ResidentOptions{Engines: []Engine{Trigram}, Budget: 64 << 20}); err != nil {
			b.Fatal(err)
		}
		for _, word := range []string{"zqx", "medium", "Client"} {
			if n != 8192 && word != "zqx" {
				continue
			}
			q := Query{Text: word, Limit: 20}
			scan := Selection{Engines: []Engine{Scan}}
			want, _, err := r.SearchWith(ctx, q, scan, false)
			if err != nil {
				b.Fatal(err)
			}
			for _, mode := range []string{"scan", "auto", "index"} {
				var selection Selection
				switch mode {
				case "scan":
					selection = scan
				case "index":
					selection.Engines = []Engine{Trigram}
				}
				b.Run(fmt.Sprintf("%d/%s/%s", n, word, mode), func(b *testing.B) {
					got, d, err := r.SearchWith(ctx, q, selection, true)
					if err != nil || !reflect.DeepEqual(got, want) {
						b.Fatalf("scan mismatch: %v", err)
					}
					samples := make([]int64, min(b.N, 50000))
					b.ReportAllocs()
					b.ResetTimer()
					for i := 0; i < b.N; i++ {
						start := time.Now()
						if _, _, err := r.SearchWith(ctx, q, selection, false); err != nil {
							b.Fatal(err)
						}
						samples[i%len(samples)] = time.Since(start).Nanoseconds()
					}
					b.StopTimer()
					slices.Sort(samples)
					b.ReportMetric(float64(samples[(len(samples)-1)/2]), "p50-ns")
					b.ReportMetric(float64(samples[(len(samples)*95-1)/100]), "p95-ns")
					b.ReportMetric(float64(d.RowsVisited), "visited")
					b.ReportMetric(float64(d.PostingsRead), "postings")
					b.ReportMetric(float64(d.MaskPositionsExamined), "mask")
					b.ReportMetric(float64(d.SelectionNS), "selection-ns")
				})
			}
		}
		r.Close()
	}
}
