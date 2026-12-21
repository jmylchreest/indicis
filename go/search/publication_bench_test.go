package search

import (
	"encoding/json"
	"fmt"
	"os"
	"strings"
	"testing"
)

func publicationPages(t testing.TB) []Doc {
	if path := os.Getenv("INDICIS_BENCH_DOCS"); path != "" {
		data, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		var docs []Doc
		if err = json.Unmarshal(data, &docs); err != nil || len(docs) == 0 {
			t.Fatal("expected nonempty document array", err)
		}
		return docs
	}
	// Match crates/indicis/benches/publication.rs.
	docs := make([]Doc, 100)
	for i := range docs {
		id := fmt.Sprintf("page%04d", i)
		docs[i] = Doc{ID: id, URL: "/" + id, Title: "Deploy " + id, Body: strings.Repeat("Public release notes for café 東京 monitoring. ", 40) + " rollback " + id, Meta: map[string]string{"type": "documentation"}}
	}
	return docs
}

func BenchmarkPublicationPurego(b *testing.B) {
	docs := publicationPages(b)
	for _, fuzzy := range []bool{false, true} {
		b.Run(fmt.Sprintf("fuzzy=%t", fuzzy), func(b *testing.B) {
			opts := BuildOptions{ManifestName: "manifest.json", Fuzzy: fuzzy, Passages: true, SkipOversizedPassages: true}
			var files mapWriter
			b.ReportAllocs()
			b.ResetTimer()
			for i := 0; i < b.N; i++ {
				files = mapWriter{}
				m, err := Build(docs, files, opts)
				if err != nil || m.DocCount != len(docs) || len(files[opts.ManifestName]) == 0 {
					b.Fatal("incomplete publication", err)
				}
			}
			b.StopTimer()
			size := 0
			for _, data := range files {
				size += len(data)
			}
			b.ReportMetric(float64(size), "output-B/op")
			b.ReportMetric(float64(len(docs)), "docs/op")
		})
	}
}
