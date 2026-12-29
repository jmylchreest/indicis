package indicis

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"slices"
	"strconv"
	"strings"
	"testing"
)

func TestCandidateContract(t *testing.T) {
	var f struct {
		Records, Updates []Record
		Deletes          []Key
		Deny             Key
		Cases            []struct {
			Mode, Text string
			Want       []string
		}
	}
	data, err := os.ReadFile("testdata/candidates.json")
	if err != nil {
		t.Fatal(err)
	}
	if err = json.Unmarshal(data, &f); err != nil {
		t.Fatal(err)
	}
	base, err := BuildSegment(f.Records, nil)
	if err != nil {
		t.Fatal(err)
	}
	view, err := FromDisjoint(base)
	if err != nil {
		t.Fatal(err)
	}
	delta, err := BuildSegment(f.Updates, f.Deletes)
	if err != nil {
		t.Fatal(err)
	}
	if err = view.Append(delta); err != nil {
		t.Fatal(err)
	}
	for _, tc := range f.Cases {
		var q CandidateQuery
		switch tc.Mode {
		case "prefix":
			q = Prefix(tc.Text)
		case "subsequence":
			q = Subsequence(tc.Text)
		default:
			t.Fatal(tc.Mode)
		}
		var got []string
		err := view.Candidates(context.Background(), q, func(k Key) bool { return k != f.Deny }, func(k Key) bool {
			if k.Namespace != "a" {
				t.Fatal(k)
			}
			got = append(got, k.ID)
			return true
		})
		slices.Sort(got)
		if err != nil || !slices.Equal(got, tc.Want) {
			t.Fatalf("%s %q: got %v, %v, want %v", tc.Mode, tc.Text, got, err, tc.Want)
		}
	}
}

func TestCandidateInterruption(t *testing.T) {
	records := make([]Record, 2000)
	for i := range records {
		records[i] = Record{Namespace: "a", ID: strconv.Itoa(i), Text: "git status"}
	}
	seg, err := BuildSegment(records, nil)
	if err != nil {
		t.Fatal(err)
	}
	var view Segments
	if err = view.Append(seg); err != nil {
		t.Fatal(err)
	}
	allow := func(Key) bool { return true }
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	n := 0
	err = view.Candidates(ctx, Subsequence("gst"), allow, func(Key) bool { n++; return true })
	if err != nil || n != 2000 {
		t.Fatalf("unbounded stream: %d, %v", n, err)
	}
	n = 0
	err = view.Candidates(ctx, Prefix("git"), allow, func(Key) bool { n++; return false })
	if err != nil || n != 1 {
		t.Fatalf("early stop: %d, %v", n, err)
	}
	n = 0
	err = view.Candidates(ctx, Prefix("git"), allow, func(Key) bool { n++; cancel(); return true })
	if err != context.Canceled || n != 1 {
		t.Fatalf("cancel: %d, %v", n, err)
	}
	if err = view.Candidates(ctx, Prefix("missing"), allow, allow); err != context.Canceled {
		t.Fatal(err)
	}

	generation := view.Generation()
	started := make(chan struct{})
	resume := make(chan struct{})
	result := make(chan error, 1)
	go func() {
		result <- view.Candidates(context.Background(), Prefix("git"), allow, func(Key) bool {
			close(started)
			<-resume
			return true
		})
	}()
	select {
	case <-started:
	case err := <-result:
		t.Fatalf("scan finished before yielding: %v", err)
	}
	err = view.Append(Segment{})
	close(resume)
	if scanErr := <-result; err != nil || scanErr != ErrStaleGeneration || view.Current(generation) {
		t.Fatalf("append: %v, scan: %v", err, scanErr)
	}
}

func TestCandidateDisjointAndCompaction(t *testing.T) {
	key := Key{"a", "1"}
	a, err := BuildSegment([]Record{{Namespace: "a", ID: "1", Text: "same"}, {Namespace: "a", ID: "2", Text: "same"}}, nil)
	if err != nil {
		t.Fatal(err)
	}
	b, err := BuildSegment([]Record{{Namespace: "b", ID: "1", Text: "same"}}, nil)
	if err != nil {
		t.Fatal(err)
	}
	del, err := BuildSegment(nil, []Key{key, key})
	if err != nil {
		t.Fatal(err)
	}
	if _, err = FromDisjoint(a, del); err == nil {
		t.Fatal("overlapping tombstone")
	}
	if _, err = FromDisjoint(a, a); err == nil {
		t.Fatal("overlapping records")
	}
	view, err := FromDisjoint(a, b)
	if err != nil {
		t.Fatal(err)
	}
	if err = view.Append(del); err != nil {
		t.Fatal(err)
	}
	generation := view.Generation()
	if err = view.Compact(); err != nil || view.Current(generation) || view.Count() != 2 {
		t.Fatal("compaction", err)
	}
	seen := make(map[Key]bool)
	err = view.Candidates(context.Background(), Prefix("same"), func(Key) bool { return true }, func(k Key) bool { seen[k] = true; return true })
	if err != nil || len(seen) != 2 || !seen[Key{"a", "2"}] || !seen[Key{"b", "1"}] {
		t.Fatal(seen, err)
	}
	original, err := FromDisjoint(a, b)
	if err != nil || original.Count() != 3 {
		t.Fatal("shared segment mutated", err)
	}
}

func TestCandidateValidation(t *testing.T) {
	for _, k := range []Key{{"", "1"}, {"a", ""}, {"a", "\xff"}, {strings.Repeat("a", 257), "1"}, {"a", strings.Repeat("1", 1025)}} {
		if _, err := BuildSegment(nil, []Key{k}); err == nil {
			t.Fatal("invalid key accepted")
		}
		if _, err := BuildSegment([]Record{{Namespace: k.Namespace, ID: k.ID}}, nil); err == nil {
			t.Fatal("invalid record accepted")
		}
	}
	if _, err := BuildSegment([]Record{{Namespace: "a", ID: "1", Text: "\xff"}}, nil); err == nil {
		t.Fatal("invalid UTF-8")
	}
	var view Segments
	allow := func(Key) bool { return true }
	if view.Candidates(context.Background(), Prefix(""), nil, allow) == nil {
		t.Fatal("missing eligibility callback")
	}
	if view.Candidates(context.Background(), Subsequence("\xff"), allow, allow) == nil {
		t.Fatal("invalid query accepted")
	}
}

func TestCandidateWindows(t *testing.T) {
	// Cross both the 1024-group mask and 64 KiB key transfer boundaries.
	var rows []Record
	want := map[Key]bool{}
	for i := 0; i < 2400; i++ {
		cmd := "go " + strconv.Itoa(i)
		if i >= 1100 {
			cmd = "git " + strconv.Itoa(i)
		}
		for j := 0; j < 3; j++ {
			id := strconv.Itoa(i) + "\x00" + strconv.Itoa(j)
			rows = append(rows, Record{Namespace: "λ", ID: id, Text: cmd})
			if i >= 1100 && j != 1 {
				want[Key{"λ", id}] = true
			}
		}
	}
	segment, err := BuildSegment(rows, nil)
	if err != nil {
		t.Fatal(err)
	}
	view, err := FromDisjoint(segment)
	if err != nil {
		t.Fatal(err)
	}
	allow := func(k Key) bool { return !strings.HasSuffix(k.ID, "\x001") }
	err = view.Candidates(context.Background(), Prefix("git "), allow, func(k Key) bool {
		if !want[k] {
			panic("unexpected or duplicate key")
		}
		delete(want, k)
		return true
	})
	if err != nil || len(want) != 0 {
		t.Fatal(err, len(want))
	}
}

func TestHistoryClosure(t *testing.T) {
	base, err := BuildSegment([]Record{{Namespace: "a", ID: "1", Text: "one"}}, nil)
	if err != nil {
		t.Fatal(err)
	}
	view, err := FromDisjoint(base)
	if err != nil {
		t.Fatal(err)
	}
	copyBatch := base
	base.Close()
	copyBatch.Close()
	if _, err = FromDisjoint(copyBatch); !errors.Is(err, ErrClosed) {
		t.Fatal(err)
	}
	if err = view.Append(base); !errors.Is(err, ErrClosed) {
		t.Fatal(err)
	}
	generation := view.Generation()
	allow := func(Key) bool { return true }
	seen := 0
	err = view.Candidates(context.Background(), Prefix("one"), allow, func(Key) bool {
		seen++
		view.Close()
		return true
	})
	if !errors.Is(err, ErrClosed) || seen != 1 || view.Current(generation) {
		t.Fatal(err, seen)
	}
	view.Close()
	if err = view.Compact(); !errors.Is(err, ErrClosed) {
		t.Fatal(err)
	}
	if err = view.Candidates(context.Background(), Prefix(""), allow, allow); !errors.Is(err, ErrClosed) {
		t.Fatal(err)
	}
}

func buildTestSegment(t *testing.T, rows []Record, deletes []Key) Segment {
	t.Helper()
	b, err := BuildSegment(rows, deletes)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(b.Close)
	return b
}

func TestAppendAfterFullDisjointOpen(t *testing.T) {
	frames := make([]Segment, 256)
	for i := range frames {
		frames[i] = buildTestSegment(t, []Record{{Namespace: "ns", ID: strconv.Itoa(i), Text: "original"}}, nil)
	}
	view, err := FromDisjoint(frames...)
	if err != nil {
		t.Fatal(err)
	}
	defer view.Close()
	before := view.Generation()
	delta := buildTestSegment(t, []Record{{Namespace: "ns", ID: "255", Text: "updated"}}, []Key{{"ns", "0"}})
	if err := view.Append(delta); err != nil {
		t.Fatal(err)
	}
	if view.Generation() != before+1 || view.Count() != 255 {
		t.Fatal(view.Generation(), view.Count())
	}
	var hits []Key
	err = view.Candidates(context.Background(), Prefix("updated"), func(Key) bool { return true }, func(k Key) bool {
		hits = append(hits, k)
		return true
	})
	if err != nil || !slices.Equal(hits, []Key{{"ns", "255"}}) {
		t.Fatal(hits, err)
	}
}

func TestAppendProjection(t *testing.T) {
	var rows []Record
	for i := 0; i < 130; i++ {
		rows = append(rows, Record{Namespace: "a", ID: strconv.Itoa(i), Text: "base"})
	}
	v, err := FromDisjoint(buildTestSegment(t, []Record{{Namespace: "b", ID: "0", Text: "other"}}, nil), buildTestSegment(t, rows, nil))
	if err != nil {
		t.Fatal(err)
	}
	defer v.Close()
	original := v.table
	for i := 0; i < 4; i++ {
		if err := v.Append(buildTestSegment(t, []Record{{Namespace: "a", ID: "99", Text: "replacement"}}, []Key{{"a", "12"}})); err != nil {
			t.Fatal(err)
		}
		if i == 0 {
			old, _ := original.Window(0)
			current, _ := v.table.Window(0)
			if old != current {
				t.Fatal("unchanged block was rebuilt")
			}
		}
		if v.Count() != 130 {
			t.Fatal(v.Count())
		}
		var seen []Key
		err = v.Candidates(context.Background(), Prefix("base"), func(k Key) bool {
			if k.Namespace == "a" && k.ID == "12" {
				t.Errorf("hidden key %v", k)
			}
			return true
		}, func(k Key) bool { seen = append(seen, k); return true })
		if err != nil || len(seen) != 128 || slices.Contains(seen, Key{"a", "99"}) {
			t.Fatal(len(seen), err)
		}
		if i == 1 {
			if err = v.Compact(); err != nil {
				t.Fatal(err)
			}
		}
	}
}

func TestCancelDuringDuplicateAuthorization(t *testing.T) {
	seg, err := BuildSegment([]Record{
		{Namespace: "a", ID: "1", Text: "git"},
		{Namespace: "a", ID: "2", Text: "git"},
		{Namespace: "a", ID: "3", Text: "git"},
	}, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer seg.Close()
	view, err := FromDisjoint(seg)
	if err != nil {
		t.Fatal(err)
	}
	defer view.Close()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	checked, emitted := 0, 0
	err = view.Candidates(ctx, Prefix("git"), func(Key) bool {
		checked++
		if checked == 3 {
			cancel()
		}
		return checked != 1
	}, func(Key) bool { emitted++; return true })
	if err != context.Canceled || checked != 3 || emitted != 1 {
		t.Fatalf("checks=%d emitted=%d err=%v", checked, emitted, err)
	}
}
