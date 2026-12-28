package indicis

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"strings"
	"testing"
)

func TestStringFrames(t *testing.T) {
	data := []byte("ISTR1\x09\x00\x00\x00\x00\x00\x00\x00\x05\x00\x00\x00\x00\x01\x02\x03\x00\x00\x00\x00\x03\x03\x00\x00\x00a\x00b")
	for i := range data {
		if _, _, e := decodeStrings(data[:i], 5); e == nil {
			t.Fatalf("accepted truncation at %d", i)
		}
	}
	v, g, e := decodeStrings(data, 5)
	if e != nil || g != 9 || v[0].Found || !v[1].Found || v[1].Present || !v[2].Null || !v[3].Present || v[3].Null || v[3].Value != "" || v[4].Value != "a\x00b" {
		t.Fatal(v, g, e)
	}
	for _, bad := range [][]byte{append([]byte(string(data)), 0), append([]byte(string(data[:len(data)-1])), 0xff)} {
		if _, _, e := decodeStrings(bad, 5); e == nil {
			t.Fatal("accepted malformed frame")
		}
	}
}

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
