//go:build indicis_local

package indicis

import (
	"context"
	"strconv"
	"strings"
	"testing"
)

func TestRotatedProjection(t *testing.T) {
	rows := make([]Record, 4)
	for i := range rows {
		rows[i] = Record{Namespace: "ns", ID: strconv.Itoa(i), Text: strings.Repeat("a", 1<<20)}
	}
	parts, err := BuildSegments(rows, []Key{{Namespace: "ns", ID: "2"}})
	if err != nil {
		t.Fatal(err)
	}
	if len(parts) < 2 {
		t.Fatal("expected rotation")
	}
	var s Segments
	defer s.Close()
	for _, p := range parts {
		defer p.Close()
		if err = s.Append(p); err != nil {
			t.Fatal(err)
		}
	}
	delta, err := BuildSegment([]Record{{Namespace: "ns", ID: "0", Text: "new"}}, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer delta.Close()
	for i := 0; i < 260; i++ {
		if err = s.Append(delta); err != nil {
			t.Fatal(i, err)
		}
	}
	var got []Key
	err = s.Candidates(context.Background(), Prefix("new"), func(Key) bool { return true }, func(k Key) bool { got = append(got, k); return true })
	if err != nil || s.Count() != 3 || len(got) != 1 || got[0].ID != "0" {
		t.Fatal(err, s.Count(), got)
	}
}

func TestWideDisjoint(t *testing.T) {
	view, err := FromDisjoint(make([]Segment, 257)...)
	if err != nil {
		t.Fatal(err)
	}
	defer view.Close()
	if view.Generation() != 257 || view.Count() != 0 {
		t.Fatal(view.Generation(), view.Count())
	}
}
