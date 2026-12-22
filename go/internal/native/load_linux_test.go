//go:build !indicis_no_native && !android && !ios && (amd64 || arm64)

package native

import (
	"os"
	"testing"
	"time"
)

func TestEmbeddedLoad(t *testing.T) {
	dir := t.TempDir()
	t.Setenv("TMPDIR", dir)
	if _, err := loadEmbedded([]byte("invalid library")); err == nil {
		t.Fatal("accepted invalid library")
	}
	start := time.Now()
	if _, err := loadNative(); err != nil {
		t.Fatal(err)
	}
	t.Logf("first load (run alone in a fresh process): %v", time.Since(start))
	entries, err := os.ReadDir(dir)
	if err != nil || len(entries) != 0 {
		t.Fatalf("extraction cleanup: %v %v", entries, err)
	}
}

func TestReleaseCall(t *testing.T) {
	if _, err := batch(&exchange{Input: []byte("invalid")}); err != nil {
		t.Fatal(err)
	}
	for i := range calls {
		table := &calls[i]
		table.Lock()
		if len(table.active) != 0 {
			t.Error("retained call handle")
		}
		table.Unlock()
	}
}

func TestCallHandleIsolation(t *testing.T) {
	// Keep more handles live than shards and release every other one.
	var ids [3 * len(calls)]uintptr
	var items [len(ids)]exchange
	for i := range ids {
		ids[i] = register(&items[i])
		defer unregister(ids[i])
	}
	for i, id := range ids {
		if i%2 == 0 {
			unregister(id)
		}
	}
	for i, id := range ids {
		want := &items[i]
		if i%2 == 0 {
			want = nil
		}
		if lookup(id) != want {
			t.Errorf("wrong exchange for handle %d", id)
		}
	}
}
