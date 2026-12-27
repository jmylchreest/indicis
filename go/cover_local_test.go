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
	unique := os.Getenv("INDICIS_UNIQUE") == "1"
	i := 0
	gen, err := client.ImportStream(ctx, path, b.TempDir(), func() (Record, error) {
		if i == rows {
			return Record{}, io.EOF
		}
		i++
		label := "group/large"
		if unique {
			label = "group/" + strconv.Itoa(100000 + i)[1:]
		}
		return Record{Namespace: "events", ID: strconv.Itoa(i), Text: "example", Fields: map[string]string{"source": label, "kind": "entry", "lang": "en", "context": "a moderately long example record for measuring full ordered projection throughput"}, Numbers: map[string]int64{"line": int64(i), "col": 1}}, nil
	})
	if err != nil {
		b.Fatal(err)
	}
	if os.Getenv("INDICIS_NARROW") == "1" {
		fields = []string{"line"}
	}
	spec := CoverFields{Label: "source", Number: "line", Select: fields}
	build := BuildCover
	if os.Getenv("INDICIS_COMPACT") == "1" {
		build = BuildCompactCover
	}
	started := time.Now()
	digest, err := build(ctx, path, dst, gen, spec)
	elapsed := time.Since(started)
	if err != nil {
		b.Fatal(err)
	}
	info, err := os.Stat(dst)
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
	if unique {
		q.Label = "group/"
		q.Prefix = true
	}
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
	typed := os.Getenv("INDICIS_COLUMNS") == "1"
	times := make([]time.Duration, b.N)
	b.ResetTimer()
	for j := range times {
		start := time.Now()
		if typed {
			page, e := r.ReadCoverColumns(ctx, q, fields)
			times[j] = time.Since(start)
			b.StopTimer()
			if e != nil || page.Count != rows || len(page.Keys) != rows {
				b.Fatal(e, page.Count)
			}
			for n, key := range page.Keys {
				if key.ID != reference.Hits[n].ID || page.Columns["line"][n].Text != key.ID {
					b.Fatal(n, key)
				}
				if j == 0 || j == b.N-1 {
					for _, field := range fields {
						expected, e := scalar(reference.Hits[n].Fields[field])
						if e != nil || page.Columns[field][n] != expected {
							b.Fatal(field, n)
						}
					}
				}
			}
			b.StartTimer()
			continue
		}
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
	b.ReportMetric(float64(info.Size()), "file-bytes")
	b.ReportMetric(float64(elapsed.Microseconds())/1000, "ms/build")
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
	columns := CoverColumns{Columns: map[string][]CoverScalar{"key": nil, "absent": nil}}
	for i := range data {
		if p.frames(data[:i], 1, &columns) == nil {
			t.Fatal(i)
		}
	}
	if err := p.frames(data, 1, &columns); err != nil {
		t.Fatal(err)
	}
	clear(data)
	if columns.Columns["key"][0] != (CoverScalar{StringScalar, "value"}) || columns.Columns["absent"][0].Kind != MissingScalar || columns.Keys[0].ID != "id" {
		t.Fatal(columns)
	}
	if p.Count != 1 || string(p.Next) != "null" || string(p.Hits[0].Fields["key"]) != `"value"` {
		t.Fatal(p)
	}
	var old CoverPage
	if err := old.decode([]byte(`{"count":3,"hits":[],"next":null}`), 0); err != nil || old.Count != 3 {
		t.Fatal(old, err)
	}
}

func TestScalarValues(t *testing.T) {
	for raw, want := range map[string]CoverScalar{
		"null": {Kind: NullScalar}, "true": {BoolScalar, "true"}, "9007199254740993": {NumberScalar, "9007199254740993"},
		`"雪\u263a"`: {StringScalar, "雪☺"}, `""`: {Kind: StringScalar},
	} {
		if v, e := scalar([]byte(raw)); e != nil || v != want {
			t.Fatal(raw, v, e)
		}
	}
	if _, e := scalar([]byte("[]")); e != ErrInvalid {
		t.Fatal(e)
	}
}
