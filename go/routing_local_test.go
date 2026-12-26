//go:build indicis_local

package indicis

import (
	"context"
	"errors"
	"strconv"
	"testing"
)

func TestAdaptiveRouting(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	var edits Changes
	for i := 0; i < 512; i++ {
		edits.Records = append(edits.Records, Record{Namespace: "ns", ID: strconv.Itoa(i), Text: "needle"})
	}
	if _, err = db.Commit(ctx, 1, edits); err != nil {
		t.Fatal(err)
	}
	before, err := db.Routing(ctx)
	if err != nil || before.Generation != 2 || len(before.Partitions) != 32 {
		t.Fatal(before, err)
	}
	if _, err = db.SplitPartition(ctx, 1, 0); !errors.Is(err, ErrStaleGeneration) {
		t.Fatal(err)
	}
	stats, err := db.SplitPartition(ctx, 2, 0)
	if err != nil || stats.Generation != 3 {
		t.Fatal(stats, err)
	}
	routing, err := db.Routing(ctx)
	if err != nil || routing.Version != 3 || len(routing.Partitions) != 33 {
		t.Fatal(routing, err)
	}
	counts := make(map[uint64]uint64)
	for _, r := range edits.Records {
		location, err := db.Locate(ctx, Key{Namespace: r.Namespace, ID: r.ID})
		if err != nil || location.Generation != routing.Generation {
			t.Fatal(location, err)
		}
		counts[location.Partition]++
	}
	var rows uint64
	for _, p := range routing.Partitions {
		if p.Rows != counts[p.ID] {
			t.Fatal(p, counts)
		}
		if p.Parent != nil && *p.Parent == 0 {
			if p.Depth != 6 || p.Blocks == 0 {
				t.Fatal(p)
			}
			rows += p.Rows
		}
	}
	if rows != before.Partitions[0].Rows || rows == 0 {
		t.Fatal(rows)
	}
	if _, err = db.SplitPartition(ctx, 3, 0); !errors.Is(err, ErrInvalid) {
		t.Fatal(err)
	}
	db.Close()
	active, err := OpenDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer active.Close()
	pin, err := active.Pin(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer pin.Close()
	if _, err = active.MergePartition(ctx, 3, 0); err != nil {
		t.Fatal(err)
	}
	if _, err = active.Commit(ctx, 4, Changes{Delete: []Key{{Namespace: "ns", ID: "1"}}}); err != nil {
		t.Fatal(err)
	}
	for handle, want := range map[*Database]int{pin: 512, active: 511} {
		got, _, err := handle.Search(ctx, Query{Text: "needle"})
		if err != nil || int(got.Total) != want {
			t.Fatal(got.Total, err)
		}
	}
	after, err := active.Routing(ctx)
	if err != nil || after.Version != 2 || len(after.Partitions) != 32 {
		t.Fatal(after, err)
	}
}
