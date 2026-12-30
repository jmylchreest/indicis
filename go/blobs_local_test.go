//go:build indicis_local

package indicis

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"reflect"
	"testing"
	"time"
)

func blobClient() NativeClient {
	return NativeClient{Weights: map[string]any{"policy": map[string]any{
		"text":    map[string]any{"kind": "text", "project": true},
		"payload": map[string]any{"kind": "bytes", "project": true, "filter": true},
		"private": map[string]any{"kind": "bytes"},
	}}}
}

func TestOpaquePayload(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	client := blobClient()
	want := []byte{0, 255, 0x80, 0, '{', 10, '}'}
	records := []Record{
		{Namespace: "n", ID: "missing", Text: "needle"},
		{Namespace: "n", ID: "a", Text: "needle", Blobs: Blobs{"private": {0xff}, "payload": want}},
		{Namespace: "n", ID: "empty", Text: "needle", Blobs: Blobs{"payload": nil}},
		{Namespace: "n", ID: "null", Text: "needle", Nulls: []string{"payload"}},
	}
	i := 0
	gen, err := client.ImportStreamWithLeafRows(ctx, dir, t.TempDir(), 128, func() (Record, error) {
		if i == len(records) {
			return Record{}, io.EOF
		}
		i++
		return records[i-1], nil
	})
	if err != nil || gen != 1 {
		t.Fatal(gen, err)
	}
	key := Key{Namespace: "n", ID: "a"}
	keys := []Key{key, {Namespace: "n", ID: "missing"}, {Namespace: "n", ID: "empty"}, {Namespace: "n", ID: "null"}, {Namespace: "n", ID: "absent"}, key}
	check := func(generation uint64, mode Residency) {
		t.Helper()
		opts := OpenOptions{ReadOnly: true, Residency: mode, Workspace: 32 << 20}
		if mode == ResidencyBudgeted {
			opts.Budget = 32 << 20
		}
		r, err := Open(ctx, dir, opts)
		if err != nil {
			t.Fatal(mode, err)
		}
		defer r.Close()
		measured, d, err := r.LookupBytesWithTimings(ctx, keys, "payload")
		if err != nil || d.Generation != generation || d.Residency != mode || d.CallNS < d.CopyNS {
			t.Fatal(mode, d, err)
		}
		if mode == ResidencyFull {
			if d.Paged != nil {
				t.Fatal(d.Paged)
			}
		} else if d.Paged == nil || d.Paged.Misses == 0 || d.Paged.PrimaryReads == 0 || d.Paged.EncodedBytes == 0 || d.Paged.Decoded == 0 || d.Paged.DirectoryReads == 0 || d.Paged.RowsExamined == 0 {
			t.Fatal(mode, d.Paged)
		}
		values, g, err := r.LookupBytes(ctx, keys, "payload")
		if !reflect.DeepEqual(values, measured) {
			t.Fatal("timed projection changed the ordered batch")
		}
		if mode == ResidencyBudgeted {
			_, warm, e := r.LookupBytesWithTimings(ctx, keys, "payload")
			if e != nil || warm.Paged == nil || warm.Paged.Misses != 0 || warm.Paged.Decoded != 0 || warm.Paged.Hits == 0 || warm.Paged.DirectoryHits == 0 || warm.Paged.PrimaryBytes+warm.Paged.AuxiliaryBytes > opts.Budget {
				t.Fatal(warm.Paged, e)
			}
		}
		measured[0].Value[0] ^= 1
		if !bytes.Equal(measured[5].Value, want) {
			t.Fatal("timed duplicate projections alias")
		}
		if v, report, e := r.LookupBytesWithTimings(ctx, keys, "private"); e == nil || v != nil || report != (ReaderDiagnostics{}) {
			t.Fatal("denied projection exposed output", e)
		}
		if err != nil || g != generation || len(values) != 6 || !values[0].Found || !values[0].Present || values[0].Null || !bytes.Equal(values[0].Value, want) || !values[1].Found || values[1].Present || !values[2].Present || values[2].Null || len(values[2].Value) != 0 || !values[3].Null || values[4].Found || !bytes.Equal(values[5].Value, want) {
			t.Fatal(mode, err, g, values)
		}
		values[0].Value[0] ^= 1
		if !bytes.Equal(values[5].Value, want) {
			t.Fatal("duplicate projections alias")
		}
		if _, _, err = r.LookupBytes(ctx, keys, "private"); err == nil {
			t.Fatal("private projection allowed")
		}
		if _, _, err = r.LookupBytes(ctx, keys, "text"); err == nil {
			t.Fatal("text accepted as bytes")
		}
		if _, _, err = r.LookupStrings(ctx, keys, "payload"); err == nil {
			t.Fatal("bytes accepted as text")
		}
		public, g, err := r.LookupMany(ctx, keys, []string{"payload"})
		var decoded struct{ Bytes []byte }
		if err != nil || g != generation || json.Unmarshal(public[0]["payload"], &decoded) != nil || !bytes.Equal(decoded.Bytes, want) {
			t.Fatal(mode, g, err)
		}
	}
	for _, mode := range []Residency{ResidencyLazy, ResidencyBudgeted, ResidencyFull} {
		check(1, mode)
	}
	updated := records[1]
	updated.Blobs = Blobs{"payload": bytes.Repeat([]byte{0, 255, 17}, 8192)}
	c := Changes{Records: []Record{records[0], updated}}
	receipt, err := AppendRanges(ctx, dir, 1, c, 1<<20, 8)
	if err != nil || receipt.Bytes >= uint64(len(updated.Blobs["payload"])+2048) {
		t.Fatal(receipt, err)
	}
	check(1, ResidencyBudgeted)
	if g, e := RecoverRanges(ctx, dir); e != nil || g != 2 {
		t.Fatal(g, e)
	}
	want = updated.Blobs["payload"]
	check(2, ResidencyBudgeted)
	w, err := client.OpenGroupWriter(ctx, dir, 2, GroupOptions{Requests: 1, Bytes: 128 << 10, Journalled: true, Checkpoint: &CheckpointOptions{Batches: 1, Bytes: 128 << 10, Interval: time.Second, Packed: true}})
	if err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	ticket, err := w.Submit(ctx, Changes{Records: []Record{records[1]}})
	if err != nil {
		t.Fatal(err)
	}
	if n, e := ticket.Wait(); e != nil || n != 3 {
		t.Fatal(n, e)
	}
	if n, e := w.Flush(); e != nil || n != 3 {
		t.Fatal(n, e)
	}
	w.Close()
	want = records[1].Blobs["payload"]
	check(3, ResidencyLazy)
	if _, err = CommitRanges(ctx, dir, 3, Changes{Records: []Record{{Namespace: "n", ID: "a", Blobs: Blobs{"payload": {1}}, Fields: map[string]string{"payload": "wrong"}}}}); err == nil {
		t.Fatal("field collision")
	}
	if _, err = CommitRanges(ctx, dir, 3, Changes{Records: []Record{{Namespace: "n", ID: "a", Blobs: Blobs{"bad\xff": {1}}}}}); !errors.Is(err, ErrInvalid) {
		t.Fatal("invalid UTF-8 key", err)
	}
	check(3, ResidencyFull)
	var exported []byte
	count, err := WalkRecords(ctx, dir, 3, func(r Record) error {
		if r.ID == "a" {
			exported = r.Blobs["payload"]
		}
		return nil
	})
	if err != nil || count != 4 || !bytes.Equal(exported, want) {
		t.Fatal(count, err, exported)
	}
}

func TestBlobBulkWriter(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	db, err := blobClient().CreateWriter(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	w, err := db.PipelinedBulkWriter(ctx, 1, BulkOptions{Records: 2, Bytes: 4096})
	if err != nil {
		t.Fatal(err)
	}
	input := bytes.Repeat([]byte{0xff}, 3000)
	if err = w.Upsert(ctx, Record{Namespace: "n", ID: "a", Text: "data", Blobs: Blobs{"payload": input}}); err != nil {
		t.Fatal(err)
	}
	clear(input)
	if err = w.Flush(ctx); err != nil {
		t.Fatal(err)
	}
	db.Close()
	r, err := Open(ctx, dir, OpenOptions{ReadOnly: true, Residency: ResidencyFull})
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	values, g, err := r.LookupBytes(ctx, []Key{{Namespace: "n", ID: "a"}}, "payload")
	if err != nil || g != 2 || !bytes.Equal(values[0].Value, bytes.Repeat([]byte{0xff}, 3000)) {
		t.Fatal(g, err)
	}
}

func TestBlobResident(t *testing.T) {
	c := blobClient()
	ctx := context.Background()
	row := Record{Namespace: "n", ID: "a", Text: "needle", Blobs: Blobs{"payload": {0xff, 0, 10}}}
	rows := []Record{row}
	q := Query{Text: "needle", Namespaces: []string{"n"}, Select: []string{"payload"}}
	check := func(results []Result, err error) {
		t.Helper()
		if err != nil || len(results) != 1 || len(results[0].Hits) != 1 || string(results[0].Hits[0].Fields["payload"]) != `{"bytes":[255,0,10]}` {
			t.Fatal(err, results)
		}
	}
	check(c.Search(ctx, rows, q))
	r, err := c.Open(ctx, rows)
	if err != nil {
		t.Fatal(err)
	}
	check(r.Search(ctx, q))
	r.Close()
	for _, format := range []Transport{0, BinaryV1} {
		r, _, err := c.OpenChunked(ctx, rows, format)
		if err != nil {
			t.Fatal(err)
		}
		check(r.Search(ctx, q))
		r.Close()
	}
	row.Blobs = Blobs{"bad\xff": {0}}
	if _, err = c.Open(ctx, []Record{row}); !errors.Is(err, ErrInvalid) {
		t.Fatal(err)
	}
}
