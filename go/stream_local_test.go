//go:build indicis_local

package indicis

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"os"
	"strings"
	"testing"
)

func TestStreamWindows(t *testing.T) {
	c := NativeClient{}
	ctx := context.Background()
	scratch := t.TempDir()
	payload := strings.Repeat("x", 512<<10)
	source := func() func() (Record, error) {
		i := 0
		return func() (Record, error) {
			i++
			row := Record{Namespace: "n", ID: "a", Text: payload}
			if i == 67 {
				row.Text = "replacement"
			}
			if i > 67 {
				return Record{}, io.EOF
			}
			return row, nil
		}
	}
	view, stats, err := c.OpenStream(ctx, scratch, source())
	if err != nil {
		t.Fatal(err)
	}
	defer view.Close()
	if stats.Frames != 34 {
		t.Fatal(stats)
	}
	dir := t.TempDir()
	if gen, err := c.ImportStream(ctx, dir, scratch, source()); err != nil || gen != 1 {
		t.Fatal(gen, err)
	}
	reader, err := OpenPagedDatabase(ctx, dir, PageOptions{Workspace: 1 << 20})
	if err != nil {
		t.Fatal(err)
	}
	defer reader.Close()
	got, _, err := reader.Search(ctx, Query{Text: "replacement"})
	if err != nil || got.Total != 1 || got.Hits[0].ID != "a" {
		t.Fatal(got, err)
	}
}

func TestStreamAbort(t *testing.T) {
	c := NativeClient{}
	scratch := t.TempDir()
	dir := t.TempDir()
	ctx := context.Background()
	stop := errors.New("interrupted")
	if _, err := c.ImportStream(ctx, dir, scratch, func() (Record, error) { return Record{}, stop }); !errors.Is(err, stop) {
		t.Fatal(err)
	}
	if gen, err := c.ImportStream(ctx, dir, scratch, func() (Record, error) { return Record{}, io.EOF }); err != nil || gen != 1 {
		t.Fatal(gen, err)
	}
	if r, _, err := c.OpenStream(ctx, scratch, func() (Record, error) { return Record{Text: strings.Repeat("a", 16<<20)}, nil }); r != nil || !errors.Is(err, ErrLimit) {
		t.Fatal(r, err)
	}
}

func TestStreamTransferBoundary(t *testing.T) {
	if os.Getenv("INDICIS_STREAM_CAPACITY") != "1" {
		t.Skip("set INDICIS_STREAM_CAPACITY=1 for the release capacity probe")
	}
	row := Record{Namespace: "n", ID: "a"}
	data, err := json.Marshal(row)
	if err != nil {
		t.Fatal(err)
	}
	// Account for the 12-byte header and JSON array brackets. Each
	// non-final frame clears the one MiB target before the closing bracket.
	row.Text = strings.Repeat("x", (1<<20)+1-14-len(data))
	for _, delta := range []int{-1, 0, 1} {
		n := 0
		view, stats, err := (NativeClient{}).OpenStream(context.Background(), t.TempDir(), func() (Record, error) {
			n++
			if n > 512 {
				return Record{}, io.EOF
			}
			r := row
			if n == 512 {
				r.Text = r.Text[:len(r.Text)-512+delta]
			}
			return r, nil
		})
		if err != nil {
			t.Fatal(err)
		}
		view.Close()
		if stats.Bytes != uint64((512<<20)+delta) || stats.Frames != 512 {
			t.Fatal(stats)
		}
	}
}

func TestStreamLeafRows(t *testing.T) {
	ctx := context.Background()
	dir, scratch := t.TempDir(), t.TempDir()
	i := 0
	next := func() (Record, error) {
		if i == 200 {
			return Record{}, io.EOF
		}
		i++
		return Record{Namespace: "n", ID: strings.Repeat("x", i), Text: "needle"}, nil
	}
	c := NativeClient{}
	for _, n := range []int{-1, 0, 4097} {
		if _, err := c.ImportStreamWithLeafRows(ctx, dir, scratch, n, next); !errors.Is(err, ErrInvalid) || i != 0 {
			t.Fatal(n, err, i)
		}
	}
	if gen, err := c.ImportStreamWithLeafRows(ctx, dir, scratch, 3, next); err != nil || gen != 1 {
		t.Fatal(gen, err)
	}
	db, err := OpenDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	r, err := db.Routing(ctx)
	if err != nil {
		t.Fatal(err)
	}
	var count uint64
	for _, p := range r.Partitions {
		if p.Rows > 3 {
			t.Fatal(p)
		}
		count += p.Rows
	}
	if count != 200 {
		t.Fatal(count)
	}
}

func TestLookupProjection(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	c := NativeClient{Weights: map[string]any{"policy": map[string]any{"text": map[string]any{"kind": "text", "project": true}}}}
	key := Key{Namespace: "ns", ID: "a"}
	sent := false
	gen, err := c.ImportStream(ctx, dir, t.TempDir(), func() (Record, error) {
		if sent {
			return Record{}, io.EOF
		}
		sent = true
		return Record{Namespace: key.Namespace, ID: key.ID, Text: "original"}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	r, err := Open(ctx, dir, OpenOptions{ReadOnly: true, Residency: ResidencyLazy, Workspace: 8 << 20})
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if _, err = CommitRanges(ctx, dir, gen, Changes{Delete: []Key{key}}); err != nil {
		t.Fatal(err)
	}
	if v, n, e := r.LookupStrings(ctx, []Key{key, {Namespace: "ns", ID: "missing"}, key}, "text"); e != nil || n != gen || len(v) != 3 || v[0] != (StringProjection{Found: true, Present: true, Value: "original"}) || v[1].Found || v[2] != v[0] {
		t.Fatal(v, n, e)
	}
	if v, n, e := r.LookupMany(ctx, []Key{key, {Namespace: "ns", ID: "missing"}, key}, []string{"text"}); e != nil || n != gen || len(v) != 3 || v[1] != nil || string(v[0]["text"]) != `"original"` || string(v[2]["text"]) != `"original"` {
		t.Fatal(v, n, e)
	}
	if v, n, e := r.Lookup(ctx, key, []string{"text"}); e != nil || n != gen || string(v["text"]) != `"original"` {
		t.Fatal(v, n, e)
	}
	if v, _, e := r.Lookup(ctx, key, nil); e != nil || v == nil || len(v) != 0 {
		t.Fatal(v, e)
	}
	if _, _, e := r.Lookup(ctx, key, []string{"private"}); e == nil {
		t.Fatal("unexpected projection")
	}
	if _, err = r.Refresh(ctx); err != nil {
		t.Fatal(err)
	}
	if v, n, e := r.Lookup(ctx, key, nil); e != nil || n != gen+1 || v != nil {
		t.Fatal(v, n, e)
	}
}

func TestPackedSyncAndPlacement(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	i := 0
	gen, err := (NativeClient{}).ImportStream(ctx, dir, t.TempDir(), func() (Record, error) {
		i++
		if i == 2 {
			return Record{}, io.EOF
		}
		return Record{Namespace: "n", ID: "hot", Text: "retained"}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	root, err := VerifySnapshot(ctx, dir, gen)
	if err != nil {
		t.Fatal(err)
	}
	dst := t.TempDir()
	report, err := SyncSnapshot(ctx, dir, dst, gen, root.RootDigest)
	if err != nil || report.CopiedObjects == 0 || report.RootDigest != root.RootDigest {
		t.Fatal(report, err)
	}
	name, err := ClusterKeys(ctx, dst, gen, []Key{{Namespace: "n", ID: "hot"}}, 1<<20)
	if err != nil || !strings.HasPrefix(name, "bundle-") {
		t.Fatal(name, err)
	}
	replica := t.TempDir()
	if err = ReplicatePack(ctx, dst, replica, name); err != nil {
		t.Fatal(err)
	}
	again, err := SyncSnapshot(ctx, dir, dst, gen, root.RootDigest)
	if err != nil || again.CopiedObjects != 0 {
		t.Fatal(again, err)
	}
}
