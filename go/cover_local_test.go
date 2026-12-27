//go:build indicis_local

package indicis

import (
	"context"
	"encoding/binary"
	"io"
	"os"
	"reflect"
	"sort"
	"strconv"
	"testing"
	"time"
)

// Include the native call, transfer and Go decoding. Verify each page outside timing.
func BenchmarkOrderedProjection(b *testing.B) {
	const rows = 7799
	ctx := context.Background()
	path, dst := b.TempDir(), b.TempDir()+"/by-line"
	policy := map[string]any{}
	fields := []string{"text", "source", "kind", "lang", "context", "line", "col"}
	for _, k := range fields {
		kind := "keyword"
		switch k {
		case "text":
			kind = "text"
		case "line", "col":
			kind = "integer"
		}
		policy[k] = map[string]any{"kind": kind, "filter": true, "project": true, "sort": k == "line"}
	}
	client := NativeClient{Weights: map[string]any{"policy": policy}}
	i := 0
	gen, err := client.ImportStream(ctx, path, b.TempDir(), func() (Record, error) {
		if i == rows {
			return Record{}, io.EOF
		}
		i++
		return Record{Namespace: "events", ID: strconv.Itoa(i), Text: "example", Fields: map[string]string{"source": "group/large", "kind": "entry", "lang": "en", "context": "a moderately long example record for measuring full ordered projection throughput"}, Numbers: map[string]int64{"line": int64(i), "col": 1}}, nil
	})
	if err != nil {
		b.Fatal(err)
	}
	spec := CoverFields{Label: "source", Number: "line", Select: fields}
	digest, err := BuildCover(ctx, path, dst, gen, spec)
	if err != nil {
		b.Fatal(err)
	}
	r, err := OpenSnapshot(ctx, path, gen, OpenOptions{Residency: ResidencyLazy})
	if err != nil {
		b.Fatal(err)
	}
	defer r.Close()
	if err = r.AttachCover(ctx, dst, spec, digest); err != nil {
		b.Fatal(err)
	}
	q := CoverQuery{Label: "group/large", Through: rows, Limit: 10000, Scope: "bench"}
	var reference CoverPage
	if err = r.callQuery(ctx, "cover_page", false, nil, &lookupRequest{CoverQuery: &q}, &reference); err != nil {
		b.Fatal(err)
	}
	read := r.ReadCover
	if os.Getenv("INDICIS_BENCH_COVER_JSON") == "1" {
		read = func(ctx context.Context, q CoverQuery) (CoverPage, error) {
			var page CoverPage
			e := r.callQuery(ctx, "cover_page", false, nil, &lookupRequest{CoverQuery: &q}, &page)
			return page, e
		}
	}
	times := make([]time.Duration, b.N)
	b.ResetTimer()
	for j := range times {
		start := time.Now()
		out, e := read(ctx, q)
		times[j] = time.Since(start)
		b.StopTimer()
		if e != nil || out.Count != rows || len(out.Hits) != rows {
			b.Fatal(e, out.Count)
		}
		if (j == 0 || j == b.N-1) && !reflect.DeepEqual(out, reference) {
			b.Fatal("projection differs from JSON response")
		}
		for n, hit := range out.Hits {
			if hit.ID != strconv.Itoa(n+1) || len(hit.Fields) != len(fields) || string(hit.Fields["line"]) != hit.ID {
				b.Fatal(n, hit)
			}
		}
		b.StartTimer()
	}
	b.StopTimer()
	sort.Slice(times, func(i, j int) bool { return times[i] < times[j] })
	b.ReportMetric(float64(times[b.N/2].Microseconds())/1000, "ms/p50")
	b.ReportMetric(float64(times[(95*b.N-1)/100].Microseconds())/1000, "ms/p95")
}

func TestCoverFrames(t *testing.T) {
	data := binary.LittleEndian.AppendUint64([]byte("ICPG1"), 1)
	data = binary.LittleEndian.AppendUint32(data, 1)
	put := func(s string) {
		data = binary.LittleEndian.AppendUint32(data, uint32(len(s)))
		data = append(data, s...)
	}
	put("null")
	put("namespace")
	put("id")
	data = binary.LittleEndian.AppendUint32(data, 1)
	put("key")
	put(`"value"`)
	var p CoverPage
	for i := range data {
		if p.decode(data[:i], 1) == nil {
			t.Fatalf("accepted %d bytes", i)
		}
	}
	if p.decode(data, 0) == nil || p.decode(append(data, 0), 1) == nil {
		t.Fatal("invalid framing")
	}
	if e := p.decode(data, 1); e != nil {
		t.Fatal(e)
	}
	clear(data)
	if p.Count != 1 || string(p.Next) != "null" || string(p.Hits[0].Fields["key"]) != `"value"` {
		t.Fatal(p)
	}
	var old CoverPage
	if err := old.decode([]byte(`{"count":3,"hits":[],"next":null}`), 0); err != nil || old.Count != 3 {
		t.Fatal(old, err)
	}
}
