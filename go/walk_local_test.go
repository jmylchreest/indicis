//go:build indicis_local

package indicis

import (
	"context"
	"errors"
	"fmt"
	"io"
	"strings"
	"testing"
)

func TestWalkRecords(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	i := 0
	next := func() (Record, error) {
		if i == 2000 {
			return Record{}, io.EOF
		}
		i++
		return Record{Namespace: "test", ID: fmt.Sprint(i), Text: "one\ntwo", Fields: map[string]string{"detail": strings.Repeat("a", 600)}}, nil
	}
	gen, err := (NativeClient{}).ImportStream(ctx, dir, t.TempDir(), next)
	if err != nil {
		t.Fatal(err)
	}
	nextGen, err := CommitRanges(ctx, dir, gen, Changes{Delete: []Key{{Namespace: "test", ID: "2"}}, Records: []Record{{Namespace: "test", ID: "1", Text: "updated"}}})
	if err != nil {
		t.Fatal(err)
	}
	stop := errors.New("stop")
	abort := func(Record) error { return stop }
	if _, err = WalkRecords(ctx, dir, gen, abort); !errors.Is(err, ErrStaleGeneration) {
		t.Fatal(err)
	}
	if _, err = WalkRecords(ctx, dir, nextGen, abort); !errors.Is(err, stop) {
		t.Fatal(err)
	}
	cancelled, cancel := context.WithCancel(ctx)
	defer cancel()
	if _, err = WalkRecords(cancelled, dir, nextGen, func(Record) error { cancel(); return nil }); !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
	seen := map[string]bool{}
	n, err := WalkRecords(ctx, dir, nextGen, func(r Record) error {
		if seen[r.ID] || r.Namespace != "test" || r.ID == "2" {
			return fmt.Errorf("unexpected key %s", r.ID)
		}
		seen[r.ID] = true
		if r.ID == "1" && r.Text != "updated" || r.ID != "1" && (r.Text != "one\ntwo" || len(r.Fields["detail"]) != 600) {
			return fmt.Errorf("wrong data for %s", r.ID)
		}
		return nil
	})
	if err != nil || n != 1999 || !seen["1"] {
		t.Fatal(n, err)
	}
}
