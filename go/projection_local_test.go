//go:build indicis_local

package indicis

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"strings"
	"testing"
)

// Use comparable escaped string payloads on the same pinned reader.
func BenchmarkProjectionTransport(b *testing.B) {
	ctx := context.Background()
	dir := b.TempDir()
	client := NativeClient{Weights: map[string]any{"policy": map[string]any{"text": map[string]any{"kind": "text"}, "value": map[string]any{"kind": "keyword", "project": true}}}}
	value := strings.Repeat("a\"b\\c:0123456789\n", 140)
	keys := make([]Key, 198)
	i := 0
	gen, e := client.ImportStreamWithLeafRows(ctx, dir, b.TempDir(), 4096, func() (Record, error) {
		if i == len(keys) {
			return Record{}, io.EOF
		}
		id := fmt.Sprint(i)
		keys[i] = Key{Namespace: "ns", ID: id}
		i++
		return Record{Namespace: "ns", ID: id, Text: id, Fields: map[string]string{"value": value}}, nil
	})
	if e != nil {
		b.Fatal(e)
	}
	r, e := Open(ctx, dir, OpenOptions{ReadOnly: true, Residency: ResidencyBudgeted, Budget: 32 << 20, Workspace: 32 << 20})
	if e != nil {
		b.Fatal(e)
	}
	defer r.Close()
	for _, method := range []string{"json", "strings"} {
		b.Run(method, func(b *testing.B) {
			b.ReportAllocs()
			for i := 0; i < b.N; i++ {
				if method == "json" {
					rows, g, err := r.LookupMany(ctx, keys, []string{"value"})
					if err != nil || g != gen || len(rows) != len(keys) {
						b.Fatal(err)
					}
					for _, row := range rows {
						var s string
						if json.Unmarshal(row["value"], &s) != nil || s != value {
							b.Fatal("wrong projection")
						}
					}
				} else {
					rows, g, err := r.LookupStrings(ctx, keys, "value")
					if err != nil || g != gen || len(rows) != len(keys) {
						b.Fatal(err)
					}
					for _, row := range rows {
						if !row.Present || row.Value != value {
							b.Fatal("wrong projection")
						}
					}
				}
			}
		})
	}
}
