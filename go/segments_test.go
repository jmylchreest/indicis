package indicis

import (
	"context"
	"encoding/json"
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
	if _, err = FromDisjoint(make([]Segment, 257)...); err == nil {
		t.Fatal("too many layers")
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
