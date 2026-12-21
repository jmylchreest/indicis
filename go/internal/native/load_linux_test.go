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
	calls.Range(func(_, _ any) bool { t.Error("retained call handle"); return false })
}
