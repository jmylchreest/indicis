package indicis

import (
	"context"
	"testing"
)

func BenchmarkBulkBuffer(b *testing.B) {
	r := Record{Namespace: "docs", ID: "id", Text: "text", Fields: map[string]string{"title": "testing", "description": "bulk snapshot"}}
	b.ReportAllocs()
	for i := 0; i < b.N; i++ {
		w, err := (*Database)(nil).BulkWriter(1, BulkOptions{})
		if err != nil {
			b.Fatal(err)
		}
		for j := 0; j < 1000; j++ {
			if err := w.Upsert(context.Background(), r); err != nil {
				b.Fatal(err)
			}
		}
	}
}
