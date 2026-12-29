package indicis

import (
	"context"
	"fmt"
	"io"
	"strings"
	"testing"
)

// BenchmarkWarmPoint compares individual projections with a fixed batch of scattered keys.
func BenchmarkWarmPoint(b *testing.B) {
	ctx := context.Background()
	dir := b.TempDir()
	client := NativeClient{Weights: map[string]any{"policy": map[string]any{"text": map[string]any{"kind": "text"}, "value": map[string]any{"kind": "keyword", "project": true}}}}
	if e := ConfigureBlockRows(ctx, dir, 128); e != nil {
		b.Fatal(e)
	}
	keys := make([]Key, 40000)
	i := 0
	gen, e := client.ImportStreamWithLeafRows(ctx, dir, b.TempDir(), 4096, func() (Record, error) {
		if i == len(keys) {
			return Record{}, io.EOF
		}
		id := fmt.Sprintf("%026d", i)
		keys[i] = Key{Namespace: "ns", ID: id}
		i++
		return Record{Namespace: "ns", ID: id, Text: id, Fields: map[string]string{"value": id + strings.Repeat("z", 192)}}, nil
	})
	if e != nil {
		b.Fatal(e)
	}
	r, e := Open(ctx, dir, OpenOptions{ReadOnly: true, Residency: ResidencyBudgeted, Budget: 32 << 20, Workspace: 32 << 20})
	if e != nil {
		b.Fatal(e)
	}
	defer r.Close()
	fields := []string{"value"}
	set := make([]Key, 512)
	for j := range set {
		set[j] = keys[j*73]
	}
	points := func(b *testing.B, j int) {
		v, g, err := r.Lookup(ctx, keys[(j*73)%len(keys)], fields)
		if err != nil || g != gen || len(v["value"]) != 220 {
			b.Fatal(g, err)
		}
	}
	batch := func(b *testing.B) {
		v, g, err := r.LookupMany(ctx, set, fields)
		if err != nil || g != gen || len(v) != len(set) {
			b.Fatal(g, err)
		}
	}
	for _, mode := range []string{"point", "point-after-batch", "batch"} {
		b.Run(mode, func(b *testing.B) {
			if err := r.Trim(ctx); err != nil {
				b.Fatal(err)
			}
			if mode == "point" {
				for j := range set {
					points(b, j)
				}
			} else {
				batch(b)
			}
			b.ReportAllocs()
			b.ResetTimer()
			for j := 0; j < b.N; j++ {
				if mode == "batch" {
					batch(b)
				} else {
					points(b, j)
				}
			}
		})
	}
}
