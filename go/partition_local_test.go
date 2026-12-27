//go:build indicis_local

package indicis

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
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

func TestRankedBatchTraversal(t *testing.T) {
	ctx := context.Background()
	path := t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	if _, err = db.Commit(ctx, 1, Changes{Records: symbolRows(150)}); err != nil {
		t.Fatal(err)
	}
	batch := RankedBatch{Generation: 2, Scope: "docs/access-1", Workers: 2, Workspace: 4 << 20, DecodedBytes: 4 << 20, PageSize: 10000,
		Queries: []RankedQuery{{Query: Query{Text: "Get", Explain: true, Limit: 149}, Stats: "time"}, {Query: Query{Text: "missing"}}}}
	first, err := SearchRankedBatch(ctx, path, batch)
	if err != nil || first.Index != 0 || len(first.Result.Hits) != 128 || first.Result.Summary.Count != 150 || first.Next == "" {
		t.Fatal(err, first.Index, len(first.Result.Hits))
	}
	batch.Cursor = first.Next
	batch.Queries[1].Text = "changed"
	if _, err = SearchRankedBatch(ctx, path, batch); !errors.Is(err, ErrExpiredCursor) {
		t.Fatal(err)
	}
	batch.Queries[1].Text = "missing"
	second, err := SearchRankedBatch(ctx, path, batch)
	if err != nil || second.Index != 0 || len(second.Result.Hits) != 21 || second.Next == "" {
		t.Fatal(err)
	}
	batch.Cursor = second.Next
	last, err := SearchRankedBatch(ctx, path, batch)
	if err != nil || last.Index != 1 || last.Result.Total != 0 || last.Next != "" {
		t.Fatal(last, err)
	}
}

func TestPagedExplanation(t *testing.T) {
	ctx := context.Background()
	path := t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	_, err = db.Commit(ctx, 1, Changes{Records: symbolRows(5)})
	db.Close()
	if err != nil {
		t.Fatal(err)
	}
	reader, err := OpenPagedDatabase(ctx, path, PageOptions{Workspace: 1 << 20})
	if err != nil {
		t.Fatal(err)
	}
	defer reader.Close()
	r, _, err := reader.Search(ctx, Query{Text: "Get", Explain: true, Limit: 1})
	if err != nil || len(r.Hits) != 1 || r.Hits[0].Explanation == nil {
		t.Fatal(r, err)
	}
}

func TestKeyAccessPages(t *testing.T) {
	ctx := context.Background()
	path := t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	var rows []Record
	fixture, err := os.ReadFile("testdata/access.json")
	if err != nil {
		t.Fatal(err)
	}
	if err = json.Unmarshal(fixture, &rows); err != nil {
		t.Fatal(err)
	}
	if _, err = db.Commit(ctx, 1, Changes{Records: rows}); err != nil {
		t.Fatal(err)
	}
	report, err := VerifySnapshot(ctx, path, 2)
	if err != nil {
		t.Fatal(err)
	}
	replica := t.TempDir()
	placement := Placement{Digest: report.RootDigest, Roots: []string{replica}, Partitions: map[uint64][]string{}}
	for _, row := range rows {
		loc, e := db.Locate(ctx, Key{"n", row.ID})
		if e != nil {
			t.Fatal(e)
		}
		placement.Partitions[loc.Partition] = []string{replica}
	}
	plan := ReplicaTransfer{Generation: 2, Digest: report.RootDigest, Budget: 4 << 20}
	for id := range placement.Partitions {
		plan.Partitions = append(plan.Partitions, id)
	}
	if _, err = StageReplica(ctx, path, replica, plan); err != nil {
		t.Fatal(err)
	}
	req := PartitionRequest{Generation: 2, Scope: "docs", Workers: 3, Workspace: 4 << 20, DecodedBytes: 4 << 20, Query: Query{Text: "needle", Limit: 1}, Group: "team", Stats: "size"}
	top, err := SearchPartitions(ctx, path, req)
	if err != nil || top.Result.Hits[0].ID != "0" {
		t.Fatal(top, err)
	}
	policy := KeyAccess{Revision: "one", Allow: []Key{{"n", "1"}, {"n", "2"}}}
	for _, kind := range []string{"partition", "placed", "batch"} {
		t.Run(kind, func(t *testing.T) {
			read := func(cursor string, a KeyAccess) (PartitionPage, error) {
				p := req
				p.Cursor = cursor
				switch kind {
				case "partition":
					return SearchPartitionsWithAccess(ctx, path, p, a)
				case "placed":
					r, e := SearchPlacedWithAccess(ctx, placement, p, a)
					return r.PartitionPage, e
				default:
					p.Query.Limit = 2
					r, e := SearchRankedBatchWithAccess(ctx, path, RankedBatch{Generation: 2, Scope: p.Scope, Workers: 3, Workspace: p.Workspace, DecodedBytes: p.DecodedBytes, Queries: []RankedQuery{{Query: p.Query, Group: p.Group, Stats: p.Stats}}, PageSize: 1, Cursor: cursor}, a)
					return r.PartitionPage, e
				}
			}
			first, e := read("", policy)
			if e != nil || first.Next == "" {
				t.Fatal(first, e)
			}
			second, e := read(first.Next, policy)
			if e != nil || second.Next != "" {
				t.Fatal(second, e)
			}
			for _, page := range []PartitionPage{first, second} {
				r := page.Result
				if r.Total != 2 || r.Groups["green"] != 2 || r.Summary == nil || r.Summary.Count != 2 || r.Summary.Min != 1 || len(r.Hits) != 1 || r.Hits[0].ID == "0" {
					t.Fatal(r)
				}
			}
			if first.Result.Hits[0].ID != "1" || second.Result.Hits[0].ID != "2" {
				t.Fatal("permission order")
			}
			for _, changed := range []KeyAccess{{Revision: "two", Allow: policy.Allow}, {Revision: "one", Allow: policy.Allow[:1]}} {
				if _, e = read(first.Next, changed); !errors.Is(e, ErrExpiredCursor) {
					t.Fatal(e)
				}
			}
			if empty, e := read("", KeyAccess{Revision: "empty"}); e != nil || empty.Result.Total != 0 {
				t.Fatal(empty, e)
			}
		})
	}
}

// Run with GOWORK=off against the pinned v0.2.0 libraries during qualification.
func TestLegacyRestrictedSearch(t *testing.T) {
	if os.Getenv("INDICIS_TEST_LEGACY") != "1" {
		t.Skip("requires legacy native module")
	}
	ctx := context.Background()
	root := t.TempDir()
	db, err := (NativeClient{}).CreateDatabase(ctx, root)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	_, err = db.Commit(ctx, 1, Changes{Records: []Record{{Namespace: "n", ID: "1", Text: "needle"}}})
	if err != nil {
		t.Fatal(err)
	}
	r, _, err := db.Search(ctx, Query{Text: "needle", Limit: 1})
	if err != nil || r.Total != 1 {
		t.Fatal(err, r)
	}
	req := PartitionRequest{Generation: 2, Scope: "docs", Workers: 1, Workspace: 4 << 20, DecodedBytes: 4 << 20, Query: Query{Text: "needle", Limit: 1}}
	page, err := SearchPartitionsWithAccess(ctx, root, req, KeyAccess{Revision: "empty"})
	if err == nil || page.Result.Total != 0 || len(page.Result.Hits) != 0 {
		t.Fatalf("legacy library did not reject restricted search: %v", err)
	}
}
