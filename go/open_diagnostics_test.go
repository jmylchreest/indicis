//go:build indicis_local

package indicis

import (
	"context"
	"errors"
	"fmt"
	"io"
	"reflect"
	"strings"
	"testing"
	"time"
)

func TestCollectionSearchDiagnostics(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	db, err := (NativeClient{}).CreateDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	if _, err = db.Commit(ctx, 1, Changes{Records: []Record{{Namespace: "n", ID: "i", Text: "needle"}}}); err != nil {
		t.Fatal(err)
	}
	if _, err = db.PublishPostings(ctx, 2); err != nil {
		t.Fatal(err)
	}
	db.Close()
	for _, mode := range []Residency{ResidencyBudgeted, ResidencyFull} {
		t.Run(string(mode), func(t *testing.T) {
			r, err := Open(ctx, dir, OpenOptions{Residency: mode, Budget: 4 << 20, Workspace: 1 << 20})
			if err != nil {
				t.Fatal(err)
			}
			defer r.Close()
			q := Query{Text: "needle", Limit: 1}
			result, d, err := r.SearchWithDiagnostics(ctx, q)
			if err != nil || len(result.Hits) != 1 || d.Residency != mode {
				t.Fatalf("%+v %+v %v", result, d, err)
			}
			if mode == ResidencyBudgeted && (d.Paged == nil || d.Paged.Used != 1 || d.Paged.BlocksVisited != 1) {
				t.Fatalf("unexpected paged counters %+v", d.Paged)
			}
			if mode == ResidencyFull && d.Resident == nil {
				t.Fatal("missing resident diagnostics")
			}
			timed, report, err := r.SearchWithTimings(ctx, q)
			if err != nil || !reflect.DeepEqual(result, timed) || report.Generation != 3 || report.Residency != mode || report.CallNS < report.CopyNS {
				t.Fatal(timed, report, err)
			}
			if mode == ResidencyBudgeted && (report.Paged == nil || report.Paged.Hits == 0 || report.Paged.Decoded != 0) {
				t.Fatal(report.Paged)
			}
			if mode == ResidencyFull && report.Resident == nil {
				t.Fatal("missing resident counters")
			}
			miss, empty, err := r.SearchWithTimings(ctx, Query{Text: "absent"})
			if err != nil || miss.Total != 0 || empty.Generation != 3 {
				t.Fatal(miss, empty, err)
			}
			stopped, cancel := context.WithCancel(ctx)
			cancel()
			if _, _, err = r.SearchWithDiagnostics(stopped, q); !errors.Is(err, context.Canceled) {
				t.Fatalf("cancellation: %v", err)
			}
		})
	}
}

func TestWeightedCompressedPages(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	if err := ConfigureBlockRows(ctx, dir, 16); err != nil {
		t.Fatal(err)
	}
	client := NativeClient{Weights: map[string]any{"fields": map[string]int{"text": 1, "title": 2}}}
	db, err := client.CreateWriter(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	rows := make([]Record, 4096)
	for j := range rows {
		title := strings.Repeat("x", 512)
		if j == 555 {
			title = "needle"
		}
		rows[j] = Record{Namespace: "docs", ID: fmt.Sprintf("%04d", j), Text: "common", Fields: map[string]string{"title": title}}
	}
	if _, err = db.Commit(ctx, 1, Changes{Records: rows}); err != nil {
		t.Fatal(err)
	}
	if _, err = db.PublishPostings(ctx, 2); err != nil {
		t.Fatal(err)
	}
	db.Close()
	r, err := Open(ctx, dir, OpenOptions{Residency: ResidencyBudgeted, Budget: 4 << 20, Workspace: 4 << 20, ReadOnly: true})
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	for n := 0; n < 3; n++ {
		result, d, err := r.SearchWithDiagnostics(ctx, Query{Text: "needle", Limit: 1})
		if err != nil || len(result.Hits) != 1 || result.Hits[0].ID != "0555" || d.Paged == nil || d.Paged.Decoded >= 16<<10 || (n > 0 && d.Paged.Decoded != 0) {
			t.Fatalf("round %d: %+v %+v %v", n, result, d.Paged, err)
		}
	}
}

// The first cancellation check runs after the gate timer starts. Holding the
// gate until it fires makes the artificial queue observable on slow machines.
func TestReaderTimingsQueued(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	sent := false
	_, err := blobClient().ImportStream(ctx, dir, t.TempDir(), func() (Record, error) {
		if sent {
			return Record{}, io.EOF
		}
		sent = true
		return Record{Namespace: "n", ID: "a", Text: "needle", Blobs: Blobs{"payload": {1}}}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	limited, err := Open(ctx, dir, OpenOptions{Budget: 1 << 20, Workspace: 128})
	if err != nil {
		t.Fatal(err)
	}
	defer limited.Close()
	if v, d, e := limited.LookupBytesWithTimings(ctx, []Key{{Namespace: "n", ID: "a"}}, "payload"); !errors.Is(e, ErrLimit) || v != nil || d != (ReaderDiagnostics{}) {
		t.Fatal(v, d, e)
	}
	limited.Close()
	r, err := Open(ctx, dir, OpenOptions{Budget: 1 << 20})
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	type probe struct {
		report ReaderDiagnostics
		err    error
	}
	queue := func(ctx context.Context, projection bool) <-chan probe {
		t.Helper()
		r.gate <- struct{}{}
		started := make(chan struct{})
		out := make(chan probe, 1)
		queued := &afterPoll{ctx, 1, func() { close(started) }}
		go func() {
			var p probe
			if projection {
				_, p.report, p.err = r.LookupBytesWithTimings(queued, []Key{{Namespace: "n", ID: "a"}}, "payload")
			} else {
				_, p.report, p.err = r.SearchWithTimings(queued, Query{Text: "needle"})
			}
			out <- p
		}()
		<-started
		return out
	}
	for _, projection := range []bool{false, true} {
		first := queue(ctx, projection)
		time.Sleep(10 * time.Millisecond)
		<-r.gate
		if p := <-first; p.err != nil || p.report.GateNS < int64(5*time.Millisecond) || p.report.Generation != 1 {
			t.Fatal(p)
		}
	}
	for _, revoke := range []bool{false, true} {
		wait, cancel := context.WithCancel(ctx)
		next := queue(wait, true)
		want := context.Canceled
		if revoke {
			r.Revoke()
			want = ErrRevoked
		}
		cancel()
		select {
		case p := <-next:
			if !errors.Is(p.err, want) || p.report != (ReaderDiagnostics{}) {
				t.Fatal(p)
			}
		case <-time.After(3 * time.Second):
			t.Fatal("queued projection did not stop")
		}
		<-r.gate
	}
}
