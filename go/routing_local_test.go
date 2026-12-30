//go:build indicis_local

package indicis

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"
)

func TestAdaptiveRouting(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	if _, err := RangeRoot(Key{Namespace: "n", ID: "\xff"}); !errors.Is(err, ErrInvalid) {
		t.Fatal(err)
	}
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
		root, e := RangeRoot(Key{Namespace: r.Namespace, ID: r.ID})
		if e != nil || root != location.Partition%32 {
			t.Fatal(root, location, e)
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

func TestCommitRanges(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	if _, err = CommitRanges(ctx, dir, 1, Changes{}); !errors.Is(err, ErrBusy) {
		t.Fatal(err)
	}
	db.Close()
	var edits Changes
	for i := 0; i < 500; i++ {
		edits.Records = append(edits.Records, Record{Namespace: "ns", ID: strconv.Itoa(i), Text: "needle"})
	}
	if n, err := CommitRanges(ctx, dir, 1, edits); err != nil || n != 2 {
		t.Fatal(n, err)
	}
	if _, err = CommitRanges(ctx, dir, 1, edits); !errors.Is(err, ErrStaleGeneration) {
		t.Fatal(err)
	}
	changes := Changes{Records: []Record{{Namespace: "ns", ID: "1", Text: "new"}}, Delete: []Key{{Namespace: "ns", ID: "2"}}}
	if n, err := CommitRanges(ctx, dir, 2, changes); err != nil || n != 3 {
		t.Fatal(n, err)
	}
	db, err = OpenWriter(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	routing, err := db.Routing(ctx)
	if err != nil || routing.Version != 4 || routing.Generation != 3 {
		t.Fatal(routing, err)
	}
	replica := t.TempDir()
	var ids []uint64
	plan := Placement{Roots: []string{replica}, Partitions: map[uint64][]string{}}
	for _, part := range routing.Partitions {
		if part.Rows > 0 {
			ids = append(ids, part.ID)
			plan.Partitions[part.ID] = plan.Roots
		}
	}
	contract, err := DescribeSnapshot(ctx, dir, 3, "example", "")
	if err != nil || contract.Manifest != 4 {
		t.Fatal(contract, err)
	}
	plan.Digest = contract.RootDigest
	if _, err = StageReplica(ctx, dir, replica, ReplicaTransfer{Generation: 3, Digest: plan.Digest, Partitions: ids, Budget: 8 << 20}); err != nil {
		t.Fatal(err)
	}
	placed, err := SearchPlaced(ctx, plan, PartitionRequest{Generation: 3, Scope: "trusted", Workers: 2, DecodedBytes: 4 << 20, Workspace: 4 << 20, Query: Query{Text: "needle", Limit: 5}})
	if err != nil || placed.Result.Total != 498 {
		t.Fatal(placed, err)
	}
	for _, n := range []uint64{2, 3} {
		req := PartitionRequest{Generation: n, Scope: "trusted", Workers: 2, DecodedBytes: 4 << 20, Workspace: 4 << 20, Query: Query{Text: "needle", Limit: 5}}
		got, err := SearchPartitions(ctx, dir, req)
		if err != nil || got.Result.Total != 500-2*int(n-2) {
			t.Fatal(got, err)
		}
	}
}

func TestJournalRanges(t *testing.T) {
	ctx := context.Background()
	path := t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	db.Close()
	changes := Changes{Records: []Record{{Namespace: "ns", ID: "1", Text: "new"}}}
	if n, e := JournalRanges(ctx, path, 1, changes); n != 2 || e != nil {
		t.Fatal(n, e)
	}
	for i := 0; i < 2; i++ {
		if n, e := RecoverRanges(ctx, path); n != 2 || e != nil {
			t.Fatal(n, e)
		}
	}
	r, e := OpenSnapshot(ctx, path, 2, OpenOptions{Residency: ResidencyLazy, Workspace: 1 << 20})
	if e != nil {
		t.Fatal(e)
	}
	defer r.Close()
	if v, _, e := r.Lookup(ctx, Key{Namespace: "ns", ID: "1"}, nil); e != nil || v == nil {
		t.Fatal(v, e)
	}
}

func TestLogRanges(t *testing.T) {
	ctx := context.Background()
	path := t.TempDir()
	db, e := (NativeClient{}).CreateWriter(ctx, path)
	if e != nil {
		t.Fatal(e)
	}
	db.Close()
	if n, e := CommitRanges(ctx, path, 1, Changes{}); n != 2 || e != nil {
		t.Fatal(n, e)
	}
	changes := Changes{Records: []Record{{Namespace: "ns", ID: "1", Text: "new"}}}
	if n, e := LogRanges(ctx, path, 2, changes); n != 3 || e != nil {
		t.Fatal(n, e)
	}
	changes.Records[0].Text = "newer"
	if n, e := ExtendRanges(ctx, path, 2, changes); n != 3 || e != nil {
		t.Fatal(n, e)
	}
	if n, e := RecoverRanges(ctx, path); n != 3 || e != nil {
		t.Fatal(n, e)
	}
}

func TestSecondary(t *testing.T) {
	ctx := context.Background()
	path := t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	db.Close()
	changes := Changes{Records: []Record{{Namespace: "ns", ID: "1", Text: "new", Fields: map[string]string{"label": "one"}}}}
	if n, e := CommitRanges(ctx, path, 1, changes); n != 2 || e != nil {
		t.Fatal(n, e)
	}
	file := t.TempDir() + "/labels"
	spec := SecondaryFields{Keyword: "label"}
	digest, err := BuildSecondary(ctx, path, file, 2, spec)
	if err != nil {
		t.Fatal(err)
	}
	r, e := OpenSnapshot(ctx, path, 2, OpenOptions{Residency: ResidencyLazy, Workspace: 1 << 20})
	if e != nil {
		t.Fatal(e)
	}
	defer r.Close()
	if e = r.LimitPages(ctx, 0, 0); e != nil {
		t.Fatal(e)
	}
	if e = r.AttachSecondary(ctx, file, spec, digest); e != nil {
		t.Fatal(e)
	}
	result, stats, e := r.SearchWithDiagnostics(ctx, Query{Text: "new", Filter: map[string]any{"eq": []string{"label", "one"}}})
	if e != nil || result.Total != 1 || stats.Paged == nil || !stats.Paged.Secondary {
		t.Fatal(e, result, stats)
	}
}

func TestCoordinatedOutputs(t *testing.T) {
	ctx := context.Background()
	path := t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	db.Close()
	changes := Changes{Records: []Record{{Namespace: "n", ID: "a", Text: "text", Fields: map[string]string{"label": "abc"}}}}
	if n, e := CommitRangesWithLeafRows(ctx, path, 1, changes, 32); e != nil || n != 2 {
		t.Fatal(n, e)
	}
	spec := SecondaryFields{Keyword: "label"}
	out := IndexOutput{Destination: t.TempDir() + "/fields", Fields: spec}
	n, d, e := CommitIndexed(ctx, path, 2, changes, []IndexOutput{out})
	if e != nil || n != 3 || len(d) != 1 {
		t.Fatal(n, d, e)
	}
	out.Previous = out.Destination
	out.Digest = d[0]
	out.Destination = t.TempDir() + "/fields"
	n, d, e = CommitIndexed(ctx, path, 3, Changes{}, []IndexOutput{out})
	if e != nil || n != 4 || len(d) != 1 {
		t.Fatal(n, d, e)
	}
	digest, e := BuildSecondary(ctx, path, t.TempDir()+"/rebuild", n, spec)
	if e != nil || digest != d[0] {
		t.Fatal(digest, e)
	}
}

func TestBlockPolicyAndShards(t *testing.T) {
	ctx := context.Background()
	path, dir := t.TempDir(), t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	db.Close()
	if err = ConfigurePages(ctx, path, PageLayout{Bytes: 16384, Cluster: "text"}); err != nil {
		t.Fatal(err)
	}
	if err = ConfigureBlockRows(ctx, path, 128); err != nil {
		t.Fatal(err)
	}
	if _, err = CommitRanges(ctx, path, 1, Changes{}); err != nil {
		t.Fatal(err)
	}
	receipt, err := AppendRanges(ctx, path, 2, Changes{Records: []Record{{Namespace: "n", ID: "1", Text: "word"}}}, 1<<20, 5)
	if err != nil || receipt.Generation != 3 || receipt.Batches != 1 {
		t.Fatal(receipt, err)
	}
	if _, err = RecoverRanges(ctx, path); err != nil {
		t.Fatal(err)
	}
	if n, e := BuildShards(ctx, path, dir, 3, SecondaryFields{}); e != nil || n != 1 {
		t.Fatal(e, n)
	}
	r, err := OpenSnapshot(ctx, path, 3, OpenOptions{Residency: ResidencyLazy, Workspace: 1 << 20, LocatorDirectory: dir})
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	live, err := Open(ctx, path, OpenOptions{Residency: ResidencyBudgeted, Budget: 65536, ReadOnly: true, LocatorDirectory: dir})
	if err != nil {
		t.Fatal(err)
	}
	defer live.Close()
	next, parts, err := CommitSharded(ctx, path, dir, 3, Changes{Records: []Record{{Namespace: "n", ID: "2", Text: "second"}}}, []SecondaryFields{{}})
	if err != nil || next != 4 || parts != 1 {
		t.Fatal(next, parts, err)
	}
	if _, _, e := CommitSharded(ctx, path, dir, 3, Changes{}, []SecondaryFields{{}}); !errors.Is(e, ErrStaleGeneration) {
		t.Fatal(e)
	}
	if gen, e := live.Refresh(ctx); e != nil || gen != 4 {
		t.Fatal(gen, e)
	}
	for reader, want := range map[*CollectionReader]bool{r: false, live: true} {
		rows, _, e := reader.LookupMany(ctx, []Key{{Namespace: "n", ID: "2"}}, nil)
		if e != nil || len(rows) != 1 || (rows[0] != nil) != want {
			t.Fatal(rows, e)
		}
	}
}

func TestCoverPages(t *testing.T) {
	ctx := context.Background()
	path, dst := t.TempDir(), t.TempDir()+"/by-line"
	db, e := (NativeClient{}).CreateWriter(ctx, path)
	if e != nil {
		t.Fatal(e)
	}
	db.Close()
	var edits Changes
	for i, id := range []string{"z", "a", "b"} {
		edits.Records = append(edits.Records, Record{Namespace: "n", ID: id, Text: "record", Fields: map[string]string{"path": "dir/file"}, Numbers: map[string]int64{"line": int64(i)}})
	}
	if _, e = CommitRanges(ctx, path, 1, edits); e != nil {
		t.Fatal(e)
	}
	spec := CoverFields{Label: "path", Number: "line"}
	digest, e := BuildCover(ctx, path, dst, 2, spec)
	if e != nil {
		t.Fatal(e)
	}
	r, e := OpenSnapshot(ctx, path, 2, OpenOptions{Residency: ResidencyLazy, Workspace: 1 << 20})
	if e != nil {
		t.Fatal(e)
	}
	defer r.Close()
	if e = r.AttachCover(ctx, dst, spec, digest); e != nil {
		t.Fatal(e)
	}
	q := CoverQuery{Label: "dir/", Prefix: true, Through: 5, Limit: 2, Scope: "v1"}
	compact, e := BuildCompactCover(ctx, path, dst+".compact", 2, spec)
	if e != nil {
		t.Fatal(e)
	}
	first, e := r.ReadCover(ctx, q)
	if e != nil || len(first.Hits) != 2 || first.Hits[0].ID != "z" {
		t.Fatal(first, e)
	}
	cols, err := r.ReadCoverColumns(ctx, q, nil)
	if err != nil || string(cols.Next) != string(first.Next) || cols.Keys[0].ID != "z" {
		t.Fatal(cols, err)
	}
	q.Cursor = cols.Next
	last, e := r.ReadCover(ctx, q)
	if e != nil || last.Count != 1 || last.Hits[0].ID != "b" {
		t.Fatal(last, e)
	}
	q.Scope = "changed"
	if _, err = r.ReadCoverColumns(ctx, q, nil); err == nil {
		t.Fatal("typed stale cursor accepted")
	}
	if _, e = r.ReadCover(ctx, q); e == nil {
		t.Fatal("stale cursor accepted")
	}
	if _, e = CommitRanges(ctx, path, 2, Changes{Delete: []Key{{Namespace: first.Hits[0].Namespace, ID: first.Hits[0].ID}}}); e != nil {
		t.Fatal(e)
	}
	updated, err := UpdateCompactCover(ctx, path, dst+".updated", 3, spec, 2, dst, digest)
	if err != nil {
		t.Fatal(err)
	}
	rebuilt, err := BuildCompactCover(ctx, path, dst+".rebuilt", 3, spec)
	if err != nil || updated != rebuilt {
		t.Fatal(err, updated, rebuilt)
	}
	converted, err := UpdateCover(ctx, path, dst+".converted", 3, spec, 2, dst+".compact", compact)
	if err != nil {
		t.Fatal(err)
	}
	next, e := UpdateCover(ctx, path, dst+".next", 3, spec, 2, dst, digest)
	if e != nil {
		t.Fatal(e)
	}
	fresh, e := BuildCover(ctx, path, dst+".fresh", 3, spec)
	if e != nil || next != fresh || next != converted {
		t.Fatal(e, next, fresh)
	}
	current, err := OpenSnapshot(ctx, path, 3, OpenOptions{Residency: ResidencyLazy, Workspace: 1 << 20})
	if err != nil {
		t.Fatal(err)
	}
	defer current.Close()
	if err = current.AttachCover(ctx, dst+".next", spec, next); err != nil {
		t.Fatal(err)
	}
	q.Scope = "v1"
	_, oldErr := current.ReadCover(ctx, q)
	_, typedErr := current.ReadCoverColumns(ctx, q, nil)
	if oldErr == nil || !errors.Is(typedErr, oldErr) {
		t.Fatal(oldErr, typedErr)
	}
	q.Cursor = nil
	q.Limit = 0
	count, err := current.ReadCoverColumns(ctx, q, nil)
	if err != nil || count.Count != 2 || len(count.Keys) != 0 {
		t.Fatal(count, err)
	}

}

func TestCollectionAdmission(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	sent := false
	_, err := (NativeClient{}).ImportStream(ctx, dir, t.TempDir(), func() (Record, error) {
		if sent {
			return Record{}, io.EOF
		}
		sent = true
		return Record{Namespace: "n", ID: "1", Text: "word"}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, limit := range []uint64{1023, 1024} {
		pool := NewResourcesWithWorkspace(ResourceLimits{}, limit)
		reader, e := OpenSnapshot(ctx, dir, 1, OpenOptions{Residency: ResidencyLazy, Workspace: 1024, Shared: pool})
		if e != nil {
			t.Fatal(e)
		}
		_, _, e = reader.Lookup(ctx, Key{Namespace: "n", ID: "missing"}, nil)
		if limit < 1024 && !errors.Is(e, ErrLimit) || limit == 1024 && e != nil {
			t.Fatal(limit, e)
		}
		usage, e := pool.Usage()
		if e != nil || usage.Collections != 0 {
			t.Fatal(usage, e)
		}
		reader.Close()
	}
}

func TestFrequencyScratch(t *testing.T) {
	ctx := context.Background()
	path := t.TempDir()
	db, e := (NativeClient{}).CreateWriter(ctx, path)
	if e != nil {
		t.Fatal(e)
	}
	db.Close()
	var changes Changes
	for n := 0; n < 2400; n++ {
		key := fmt.Sprint(n)
		changes.Records = append(changes.Records, Record{Namespace: "n", ID: key, Text: "sample " + key})
	}
	if _, e = CommitRanges(ctx, path, 1, changes); e != nil {
		t.Fatal(e)
	}
	reader, e := OpenSnapshot(ctx, path, 2, OpenOptions{Residency: ResidencyLazy, Workspace: 65536})
	if e != nil {
		t.Fatal(e)
	}
	defer reader.Close()
	q := Query{Text: "sample", Limit: 5}
	if err := reader.SetFrequencyScratch(ctx, t.TempDir()); err != nil {
		t.Fatal(err)
	}
	result, _, e := reader.Search(ctx, q)
	if e != nil || result.Unique != 2400 || result.Total != 2400 {
		t.Fatal(result, e)
	}
	if e = reader.SetFrequencyScratch(ctx, ""); e != nil {
		t.Fatal(e)
	}
	if _, _, e = reader.Search(ctx, q); e == nil {
		t.Fatal("expected workspace limit")
	}
}

func TestGroupWriter(t *testing.T) {
	for _, pipeline := range []bool{false, true} {
		for _, incremental := range []bool{false, true} {
			t.Run(fmt.Sprintf("pipeline=%t/incremental=%t", pipeline, incremental), func(t *testing.T) { testGroupWriter(t, pipeline, incremental) })
		}
	}
}
func testGroupWriter(t *testing.T, pipeline, incremental bool) {
	ctx := context.Background()
	client := NativeClient{}
	dir := t.TempDir()
	sent := false
	_, err := client.ImportStream(ctx, dir, t.TempDir(), func() (Record, error) {
		if sent {
			return Record{}, io.EOF
		}
		sent = true
		return Record{Namespace: "n", ID: "1", Text: "old"}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	w, err := client.OpenGroupWriter(ctx, dir, 1, GroupOptions{Requests: 8, Bytes: 4096, Delay: time.Minute, Journalled: true, Pipelined: pipeline, Incremental: incremental})
	if err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	var tickets [4]*GroupTicket
	var wg sync.WaitGroup
	for i := range tickets {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			ticket, e := w.Submit(ctx, Changes{Records: []Record{{Namespace: "n", ID: strconv.Itoa(i), Text: "new"}}})
			if e != nil {
				t.Error(e)
				return
			}
			tickets[i] = ticket
		}(i)
	}
	wg.Wait()
	if n, e := w.Flush(); n != 2 || e != nil {
		t.Fatal(n, e)
	}
	for _, ticket := range tickets {
		if ticket == nil {
			t.Fatal("missing ticket")
		}
		if n, e := ticket.Wait(); n != 2 || e != nil {
			t.Fatal(n, e)
		}
		if _, e := ticket.Wait(); !errors.Is(e, ErrClosed) {
			t.Fatal(e)
		}
	}
	if e := w.Close(); e != nil {
		t.Fatal(e)
	}
	if _, e := w.Flush(); !errors.Is(e, ErrClosed) {
		t.Fatal(e)
	}
}

func TestAdaptiveJournal(t *testing.T) {
	ctx := context.Background()
	client := NativeClient{}
	dir := t.TempDir()
	sent := false
	_, err := client.ImportStream(ctx, dir, t.TempDir(), func() (Record, error) {
		if sent {
			return Record{}, io.EOF
		}
		sent = true
		return Record{Namespace: "n", ID: "1", Text: "old"}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	opts := GroupOptions{Requests: 1, Bytes: 128 << 10, Journalled: true, Checkpoint: &CheckpointOptions{AdaptiveJournal: true, InlineJournal: true, Batches: 8, Bytes: 1 << 20, Interval: time.Minute}}
	if _, err = client.OpenGroupWriter(ctx, dir, 1, opts); err == nil {
		t.Fatal("accepted conflicting journal modes")
	}
	opts.Checkpoint.InlineJournal = false
	w, err := client.OpenGroupWriter(ctx, dir, 1, opts)
	if err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	for i := 0; i < 17; i++ {
		id := "1"
		size := 1024
		if i >= 8 {
			id = strconv.Itoa(i)
			size = 12000
		}
		if i == 16 {
			size = 70000
		}
		ticket, e := w.SubmitWait(ctx, Changes{Records: []Record{{Namespace: "n", ID: id, Text: strings.Repeat("x", size)}}}, time.Second)
		if e != nil {
			t.Fatal(e)
		}
		if n, e := ticket.Wait(); e != nil || n != uint64(2+i/8) {
			t.Fatal(n, e)
		}
	}
	if n, e := w.Flush(); e != nil || n != 4 {
		t.Fatal(n, e)
	}
	if stats, e := w.Stats(); e != nil || stats.JournalPromotions != 1 || stats.InlineGroups != 13 || stats.JournalGroups != 17 {
		t.Fatal(stats, e)
	}
}

func TestCheckpointGroups(t *testing.T) {
	ctx := context.Background()
	client := NativeClient{}
	dir := t.TempDir()
	sent := false
	_, err := client.ImportStream(ctx, dir, t.TempDir(), func() (Record, error) {
		if sent {
			return Record{}, io.EOF
		}
		sent = true
		return Record{Namespace: "n", ID: "1", Text: "old"}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	opts := GroupOptions{Requests: 1, Bytes: 4096, Journalled: true, Incremental: true, Checkpoint: &CheckpointOptions{Batches: 3, Bytes: 8192, Interval: time.Minute}}
	w, err := client.OpenGroupWriter(ctx, dir, 1, opts)
	if err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	for i, want := range []uint64{2, 2, 2, 3} {
		ticket, e := w.SubmitWait(ctx, Changes{Records: []Record{{Namespace: "n", ID: "1", Text: strconv.Itoa(i)}}}, time.Second)
		if e != nil {
			t.Fatal(e)
		}
		n, e := ticket.Wait()
		if e != nil || n != want {
			t.Fatal(n, e)
		}
	}
	if n, e := w.Flush(); n != 3 || e != nil {
		t.Fatal(n, e)
	}
	if e := w.Close(); e != nil {
		t.Fatal(e)
	}
	opts.Pipelined = true
	opts.Checkpoint.Parallel = true
	opts.Checkpoint.Packed = true
	opts.Checkpoint.InlineJournal = true
	opts.Bytes = 512
	opts.Requests = 8
	opts.Delay = time.Minute
	async, e := client.OpenGroupWriter(ctx, dir, 3, opts)
	if e != nil {
		t.Fatal(e)
	}
	defer async.Close()
	change := func(n int) Changes {
		return Changes{Records: []Record{{Namespace: "n", ID: "1", Text: strings.Repeat("x", n)}}}
	}
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	if _, e = async.TrySubmit(cancelled, change(300), 0); !errors.Is(e, context.Canceled) {
		t.Fatal(e)
	}
	if _, e = async.TrySubmit(ctx, change(600), 0); !errors.Is(e, ErrLimit) || errors.Is(e, ErrQueueFull) {
		t.Fatal(e)
	}
	a, e := async.TrySubmit(ctx, change(300), 0)
	if e != nil {
		t.Fatal(e)
	}
	if _, e = async.TrySubmit(ctx, change(300), 0); !errors.Is(e, ErrQueueFull) || !errors.Is(e, ErrLimit) {
		t.Fatal(e)
	}
	b, e := async.TrySubmit(ctx, change(300), time.Second)
	if e != nil {
		t.Fatal(e)
	}
	if _, e = async.Flush(); e != nil {
		t.Fatal(e)
	}
	stats, e := async.Stats()
	if e == nil && (stats.LeafVisits == 0 || stats.LeafDecodedBytes == 0 || stats.LeafEncodedBytes == 0 || stats.LocatorBytes == 0) {
		t.Fatal(stats)
	}
	if e != nil || stats.Accepted != 2 || stats.Published != 2 || stats.JournalGroups != 2 || stats.JournalFiles != 2 || stats.JournalBytes == 0 || stats.Generations == 0 || stats.PeakBacklog == 0 || stats.ObjectFiles == 0 || stats.ObjectFiles >= stats.Objects || stats.ObjectBytes == 0 || stats.ObjectNS < stats.ObjectSyncNS || stats.StageNS == 0 || stats.VerifyNS == 0 || stats.MaxLagNS == 0 || stats.PublisherWaitNS == 0 {
		t.Fatal(stats, e)
	}
	if stats.FileSyncs < stats.ObjectFiles+stats.JournalFiles || stats.MaxFileSyncKind == "" || stats.MaxFileSyncNS > stats.FileSyncNS || stats.FileSyncNS < stats.ObjectSyncNS {
		t.Fatal(stats)
	}
	if stats.DirectorySyncs > 0 && (stats.MaxDirectorySyncKind == "" || stats.MaxDirectorySyncNS > stats.DirectorySyncNS) {
		t.Fatal(stats)
	}
	for _, ticket := range []*GroupTicket{a, b} {
		if _, e = ticket.Wait(); e != nil {
			t.Fatal(e)
		}
	}
	if e = async.Close(); e != nil {
		t.Fatal(e)
	}
	entries, e := os.ReadDir(dir)
	if e != nil {
		t.Fatal(e)
	}
	var names []string
	for _, entry := range entries {
		names = append(names, entry.Name())
	}
	if report, e := CompactPacks(ctx, dir, names, false); e != nil || report.Packs != 0 {
		t.Fatal(report, e)
	}
	if _, e := CompactPacks(cancelled, dir, names, true); !errors.Is(e, context.Canceled) {
		t.Fatal(e)
	}

}

func TestCompactPacks(t *testing.T) {
	ctx, dir := context.Background(), t.TempDir()
	client := NativeClient{}
	db, err := client.CreateWriter(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	db.Close()
	if _, err = CommitRanges(ctx, dir, 1, Changes{}); err != nil {
		t.Fatal(err)
	}
	w, err := client.OpenGroupWriter(ctx, dir, 2, GroupOptions{
		Requests: 1, Bytes: 65536, Journalled: true,
		Checkpoint: &CheckpointOptions{Packed: true, InlineJournal: true, Batches: 1, Bytes: 65536, Interval: time.Second},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	var edits Changes
	for i := 0; i < 128; i++ {
		edits.Records = append(edits.Records, Record{Namespace: "n", ID: strconv.Itoa(i), Text: "before"})
	}
	if _, err = w.Commit(ctx, edits); err != nil {
		t.Fatal(err)
	}
	if err = w.Close(); err != nil {
		t.Fatal(err)
	}
	edits.Records = edits.Records[:1]
	edits.Records[0].Text = "after"
	if _, err = CommitRanges(ctx, dir, 3, edits); err != nil {
		t.Fatal(err)
	}
	db, err = OpenWriter(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	_, err = db.Collect(ctx, 4, 1, true)
	db.Close()
	if err != nil {
		t.Fatal(err)
	}
	before, err := VerifySnapshot(ctx, dir, 4)
	if err != nil {
		t.Fatal(err)
	}
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	var names []string
	for _, entry := range entries {
		names = append(names, entry.Name())
	}
	plan, err := CompactPacks(ctx, dir, names, false)
	if err != nil || plan.Packs == 0 || plan.BeforeBytes <= plan.AfterBytes {
		t.Fatal(plan, err)
	}
	if _, e := CompactPacksStep(ctx, dir, names, 0); !errors.Is(e, ErrInvalid) {
		t.Fatal(e)
	}
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	if _, e := CompactPacksStep(cancelled, dir, names, 1); !errors.Is(e, context.Canceled) {
		t.Fatal(e)
	}
	var applied PackCompaction
	for len(names) > 0 {
		step, e := CompactPacksStep(ctx, dir, names, 1)
		if e != nil || step.Consumed < 1 || step.Consumed > len(names) || step.Report.Packs > 1 {
			t.Fatal(step, e)
		}
		if step.Report.Packs > 0 && (step.LocatorBytes == 0 || step.FileSyncs <= step.Report.Packs) {
			t.Fatalf("missing locator write counters: %+v", step)
		}
		applied.Packs += step.Report.Packs
		applied.Members += step.Report.Members
		applied.BeforeBytes += step.Report.BeforeBytes
		applied.AfterBytes += step.Report.AfterBytes
		names = names[step.Consumed:]
	}
	if applied != plan {
		t.Fatal(applied, plan)
	}
	if after, e := VerifySnapshot(ctx, dir, 4); e != nil || before.RootDigest != after.RootDigest {
		t.Fatal(after, e)
	}
}

func TestGroupWriterLeafReuse(t *testing.T) {
	ctx := context.Background()
	p := t.TempDir()
	if err := ConfigureBlockRows(ctx, p, 4); err != nil {
		t.Fatal(err)
	}
	var rows []Record
	for i := 0; len(rows) < 32; i++ {
		id := fmt.Sprintf("%06d", i)
		root, err := RangeRoot(Key{Namespace: "n", ID: id})
		if err != nil {
			t.Fatal(err)
		}
		if root == 0 {
			rows = append(rows, Record{Namespace: "n", ID: id, Text: "old"})
		}
	}
	client := NativeClient{}
	pos := 0
	gen, err := client.ImportStream(ctx, p, t.TempDir(), func() (Record, error) {
		if pos == len(rows) {
			return Record{}, io.EOF
		}
		pos++
		return rows[pos-1], nil
	})
	if err != nil {
		t.Fatal(err)
	}
	w, err := client.OpenGroupWriter(ctx, p, gen, GroupOptions{
		Journalled: true, Incremental: true, Requests: 1, Bytes: 65536,
	})
	if err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	for _, text := range []string{"warm", "changed"} {
		row := rows[6]
		row.Text = text
		gen, err = w.Commit(ctx, Changes{Records: []Record{row}})
		if err != nil {
			t.Fatal(err)
		}
		if head, e := w.Flush(); e != nil || head != gen {
			t.Fatal(head, gen, e)
		}
	}
	s, err := w.Stats()
	if err != nil || s.LeafVisits != 2 || s.DistinctLeaves != 1 || s.UntrackedLeafVisits != 0 ||
		s.LeafSkippedBlocks != 7 || s.LeafBlockReads != 9 || s.ReusedBlocks != 14 ||
		s.LeafReadBytes == 0 || s.LeafReusedDecodedBytes == 0 || s.PeakLeafRouteBytes == 0 {
		t.Fatal(s, err)
	}
}
