//go:build indicis_local

package indicis

import (
	"context"
	"errors"
	"fmt"
	"reflect"
	"testing"
)

func TestPartitionPages(t *testing.T) {
	ctx := context.Background()
	path := t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	var rows []Record
	for i := 0; i < 360; i++ {
		rows = append(rows, Record{Namespace: "docs", ID: fmt.Sprintf("%04d", i), Text: fmt.Sprintf("needle %d", i%41), Time: int64(i % 5), Fields: map[string]string{"team": "green"}, Numbers: map[string]int64{"size": int64(i)}})
	}
	if _, err = db.Commit(ctx, 1, Changes{Records: rows}); err != nil {
		t.Fatal(err)
	}
	if _, err = db.PartitionSummaries(ctx, 1, true); !errors.Is(err, ErrStaleGeneration) {
		t.Fatal(err)
	}
	s, err := db.PartitionSummaries(ctx, 2, true)
	if err != nil || s.Generation != 3 {
		t.Fatal(s, err)
	}
	req := PartitionRequest{Generation: 3, Scope: "sample-v1", Workers: 3, Workspace: 4 << 20, DecodedBytes: 4 << 20, Query: Query{Text: "needle", Limit: 7, Distinct: true}, Group: "team", Stats: "size"}
	var hits []Hit
	for {
		page, err := SearchPartitions(ctx, path, req)
		if err != nil {
			t.Fatal(err)
		}
		r := page.Result
		if r.Groups["green"] != 360 || r.Summary == nil || r.Summary.Count != 360 || r.Total != 360 || r.Unique != 41 || page.Stats.Workers > 3 || page.Stats.DecodedBytes == 0 {
			t.Fatal(r, page.Stats)
		}
		hits = append(hits, r.Hits...)
		if page.Next == "" {
			break
		}
		if len(hits) > 41 {
			t.Fatal("repeated continuation")
		}
		req.Cursor = page.Next
		req.Workers = 1
	}
	want, err := (NativeClient{}).Search(ctx, rows, Query{Text: "needle", Distinct: true, Limit: 41})
	if err != nil || !reflect.DeepEqual(hits, want[0].Hits) {
		t.Fatal("scan mismatch", err)
	}
	req.Scope = "sample-v2"
	if _, err = SearchPartitions(ctx, path, req); !errors.Is(err, ErrExpiredCursor) {
		t.Fatal(err)
	}
	req.Cursor = ""
	req.Workspace = 1
	if _, err = SearchPartitions(ctx, path, req); !errors.Is(err, ErrLimit) {
		t.Fatal(err)
	}
	req.Query.Text = "absent"
	miss, err := SearchPartitions(ctx, path, req)
	if err != nil || miss.Stats.Pruned != 32 || miss.Stats.Blocks != 0 || miss.Stats.Directories != 0 {
		t.Fatal(err, miss.Stats)
	}
	stopped, cancel := context.WithCancel(ctx)
	cancel()
	if _, err = SearchPartitions(stopped, path, req); !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
	if _, err = db.PartitionSummaries(ctx, 3, false); err != nil {
		t.Fatal(err)
	}
}

func TestPlacedSearch(t *testing.T) {
	ctx := context.Background()
	path, a, b := t.TempDir(), t.TempDir(), t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	records := []Record{{Namespace: "n", ID: "a", Text: "needle"}}
	if _, err = db.Commit(ctx, 1, Changes{Records: records}); err != nil {
		t.Fatal(err)
	}
	loc, err := db.Locate(ctx, Key{Namespace: "n", ID: "a"})
	if err != nil {
		t.Fatal(err)
	}
	report, err := VerifySnapshot(ctx, path, 2)
	if err != nil {
		t.Fatal(err)
	}
	plan := ReplicaTransfer{Generation: 2, Digest: report.RootDigest, Partitions: []uint64{loc.Partition}}
	if _, err = StageReplica(ctx, path, b, plan); !errors.Is(err, ErrLimit) {
		t.Fatal(err)
	}
	plan.Budget = 1 << 20
	if _, err = StageReplica(ctx, path, b, plan); err != nil {
		t.Fatal(err)
	}
	hosts := []string{a, b}
	placement := Placement{Digest: plan.Digest, Roots: hosts, Partitions: map[uint64][]string{loc.Partition: hosts}}
	req := PartitionRequest{Generation: 2, Scope: "trusted", Workers: 2, Workspace: 1 << 20, DecodedBytes: 1 << 20, Query: Query{Text: "needle", Limit: 10}}
	page, err := SearchPlaced(ctx, placement, req)
	if err != nil || page.Result.Total != 1 || page.Failures < 2 || page.Bytes == 0 || page.Attempts != 2*page.Failures {
		t.Fatal(page, err)
	}
	req.Cursor = "bad"
	if _, err = SearchPlaced(ctx, placement, req); !errors.Is(err, ErrExpiredCursor) {
		t.Fatal(err)
	}
}
