//go:build indicis_local

package indicis

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"os"
	"reflect"
	"slices"
	"strconv"
	"sync"
	"testing"
	"time"
)

// Each measured pair searches and projects the same pinned generations. A
// background writer changes those exact keys, so following the head or
// returning a partial batch would fail the parity check.
func BenchmarkReaderTimings(b *testing.B) {
	b.Run("alternating", func(b *testing.B) { measureReader(b, "alternating", false) })
	for _, mode := range []string{"plain", "timed", "primary", "ranked", "both", "shared", "separate"} {
		for _, pressure := range []bool{false, true} {
			b.Run(fmt.Sprintf("%s/pressure=%t", mode, pressure), func(b *testing.B) {
				measureReader(b, mode, pressure)
			})
		}
	}
}

func measureReader(b *testing.B, mode string, pressure bool) {
	ctx := context.Background()
	check := func(err error) {
		b.Helper()
		if err != nil {
			b.Fatal(err)
		}
	}
	ranked, primary := b.TempDir(), b.TempDir()
	client := blobClient()
	rw, err := (NativeClient{}).CreateWriter(ctx, ranked)
	check(err)
	defer rw.Close()
	rows := make([]Record, 512)
	for i := range rows {
		rows[i] = Record{Namespace: "n", ID: strconv.Itoa(i), Text: "needle " + strconv.Itoa(i)}
	}
	gen, err := rw.Commit(ctx, 1, Changes{Records: rows})
	check(err)
	check(ConfigureBlockRows(ctx, primary, 8))
	pos := 0
	pgen, err := client.ImportStreamWithLeafRows(ctx, primary, b.TempDir(), 128, func() (Record, error) {
		if pos == len(rows) {
			return Record{}, io.EOF
		}
		row := rows[pos]
		row.Blobs = Blobs{"payload": bytes.Repeat([]byte{byte(pos), 255}, 1024)}
		pos++
		return row, nil
	})
	check(err)
	type readers struct{ search, project *CollectionReader }
	open := func(path string) *CollectionReader {
		r, e := Open(ctx, path, OpenOptions{ReadOnly: true, Residency: ResidencyBudgeted, Budget: 4 << 20, Workspace: 4 << 20})
		check(e)
		b.Cleanup(r.Close)
		return r
	}
	pair := readers{open(ranked), open(primary)}
	q := Query{Text: "needle", Limit: 16}
	hits, stats, err := pair.search.Search(ctx, q)
	check(err)
	if stats.Generation != gen.Generation || hits.Total != len(rows) || len(hits.Hits) != q.Limit {
		b.Fatal("search fixture")
	}
	keys := make([]Key, len(hits.Hits))
	for i, h := range hits.Hits {
		keys[i] = Key{Namespace: h.Namespace, ID: h.ID}
	}
	values, generation, err := pair.project.LookupBytes(ctx, keys, "payload")
	check(err)
	if generation != pgen || len(values) != len(keys) || !values[0].Present {
		b.Fatal("projection fixture")
	}

	var workers sync.WaitGroup
	done := make(chan struct{})
	defer func() { close(done); workers.Wait() }()
	// Finish one iteration before sampling to exclude writer startup.
	start := func(work func(int) error) {
		ready := make(chan struct{})
		workers.Add(1)
		go func() {
			defer workers.Done()
			for i := 0; ; i++ {
				err := work(i)
				if i == 0 {
					close(ready)
				}
				if err != nil {
					b.Error(err)
					return
				}
				select {
				case <-done:
					return
				default:
				}
			}
		}()
		<-ready
	}
	if mode == "primary" || mode == "both" {
		writer, e := client.OpenGroupWriter(ctx, primary, pgen, GroupOptions{
			Requests: 1, Bytes: 1 << 20, Journalled: true, Pipelined: true, Incremental: true,
			Checkpoint: &CheckpointOptions{Packed: true, Batches: 8, Bytes: 8 << 20, Interval: time.Second},
		})
		check(e)
		b.Cleanup(func() {
			if err := writer.Close(); err != nil {
				b.Error(err)
			}
		})
		start(func(i int) error {
			row := Record{Namespace: "n", ID: keys[i%len(keys)].ID, Text: "updated", Blobs: Blobs{"payload": bytes.Repeat([]byte{byte(i)}, 2048)}}
			_, e := writer.Commit(ctx, Changes{Records: []Record{row}})
			return e
		})
	}
	if mode == "ranked" || mode == "both" {
		n := gen.Generation
		start(func(i int) error {
			row := Record{Namespace: "n", ID: keys[i%len(keys)].ID, Text: "updated " + strconv.Itoa(i)}
			stats, e := rw.Commit(ctx, n, Changes{Records: []Record{row}})
			n = stats.Generation
			return e
		})
	}
	if mode == "shared" || mode == "separate" {
		other := pair
		if mode == "separate" {
			other = readers{open(ranked), open(primary)}
		}
		start(func(int) error {
			if _, _, err := other.search.Search(ctx, q); err != nil {
				return err
			}
			_, _, err := other.project.LookupBytes(ctx, keys, "payload")
			return err
		})
	}
	if pressure {
		f, e := os.CreateTemp(b.TempDir(), "sync")
		check(e)
		b.Cleanup(func() {
			if err := f.Close(); err != nil {
				b.Error(err)
			}
		})
		buf := make([]byte, 256<<10)
		start(func(i int) error {
			buf[0] = byte(i)
			if _, err := f.WriteAt(buf, int64(i%32)*int64(len(buf))); err != nil {
				return err
			}
			return f.Sync()
		})
	}

	wall := make([]int64, b.N)
	gate := make([]int64, b.N)
	native := make([]int64, b.N)
	decode := make([]int64, b.N)
	series := map[string][]int64{"pair": wall, "gate": gate, "call": native, "decode": decode}
	var plain []int64
	if mode == "alternating" {
		plain = make([]int64, b.N)
		series["plain"] = plain
	}
	probe := func(i int, timed bool) {
		var search, projection ReaderDiagnostics
		var got Result
		var fields []ByteProjection
		now := time.Now()
		if !timed {
			var stats DatabaseStats
			got, stats, err = pair.search.Search(ctx, q)
			search.Generation = stats.Generation
			if err == nil {
				fields, projection.Generation, err = pair.project.LookupBytes(ctx, keys, "payload")
			}
		} else {
			got, search, err = pair.search.SearchWithTimings(ctx, q)
			if err == nil {
				fields, projection, err = pair.project.LookupBytesWithTimings(ctx, keys, "payload")
			}
		}
		elapsed := time.Since(now).Nanoseconds()
		if timed || plain == nil {
			wall[i] = elapsed
			gate[i] = search.GateNS + projection.GateNS
			native[i] = search.CallNS + projection.CallNS
			decode[i] = search.UnmarshalNS + projection.UnmarshalNS
		} else {
			plain[i] = elapsed
		}
		check(err)
		if search.Generation != gen.Generation || projection.Generation != pgen || !reflect.DeepEqual(hits, got) || !reflect.DeepEqual(values, fields) {
			b.Fatal("pinned results changed")
		}
	}
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if mode == "alternating" {
			probe(i, i%2 == 0)
			probe(i, i%2 != 0)
		} else {
			probe(i, mode != "plain")
		}
	}
	b.StopTimer()
	for label, series := range series {
		slices.Sort(series)
		for _, pct := range []int{50, 95, 99} {
			b.ReportMetric(float64(series[(b.N*pct+99)/100-1])/1000, fmt.Sprintf("%s-p%d-us", label, pct))
		}
	}
}
