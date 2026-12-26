package indicis

import (
	"context"
	"errors"
	"testing"
)

func TestDeferredCommitWorkerLifetime(t *testing.T) {
	ctx := context.Background()
	path := t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	if db.state.commits != nil {
		t.Fatal("eager worker")
	}
	stopped, cancel := context.WithCancel(ctx)
	cancel()
	if _, err = db.Commit(stopped, 1, Changes{}); !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
	if db.state.commits != nil {
		t.Fatal("cancelled commit started a worker")
	}
	for gen := uint64(1); gen <= 3; gen++ {
		if _, err = db.Commit(ctx, gen, Changes{Records: []Record{{ID: "id", Namespace: "ns", Text: "needle"}}}); err != nil {
			t.Fatal(err)
		}
	}
	if db.state.commits == nil {
		t.Fatal("no worker")
	}
	db.Close()
	db.Close()
	if db.state.commits != nil {
		t.Fatal("retained worker")
	}
	if _, err = db.Commit(ctx, 4, Changes{}); !errors.Is(err, ErrClosed) {
		t.Fatal(err)
	}
	reopened, err := OpenDatabase(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer reopened.Close()
	result, _, err := reopened.Search(ctx, Query{Text: "needle", Limit: 1})
	if err != nil || len(result.Hits) != 1 {
		t.Fatalf("reopen %v %v", result, err)
	}
}
