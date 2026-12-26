//go:build indicis_local

package indicis

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"testing"
)

func TestSnapshotContractVector(t *testing.T) {
	ctx := context.Background()
	path := t.TempDir()
	data := []byte(`{"version":1,"generation":1,"weights":{}}`)
	hash := sha256.Sum256(data)
	if err := os.WriteFile(filepath.Join(path, "commit-1"), append(hash[:], data...), 0600); err != nil {
		t.Fatal(err)
	}
	inventory := filepath.Join(t.TempDir(), "objects.jsonl")
	c, err := DescribeSnapshot(ctx, path, 1, "example", inventory)
	if err != nil {
		t.Fatal(err)
	}
	lines, err := os.ReadFile(inventory)
	if err != nil {
		t.Fatal(err)
	}
	got := sha256.Sum256(lines)
	if c.InventoryDigest != "0729c7a271ce612481b02db9bc603e35e09c93b5a1307cf74d8419f529554dda" || hex.EncodeToString(got[:]) != c.InventoryDigest || c.RootBytes != 73 || c.Objects != 1 {
		t.Fatal(c)
	}
	caps, err := SnapshotCapabilities(ctx)
	if err != nil || !slices.Contains(caps, "manifest-1") || !slices.Contains(caps, "raw") {
		t.Fatal(caps, err)
	}
	if err = VerifyContract(ctx, path, c); err != nil {
		t.Fatal(err)
	}
	if _, err = DescribeSnapshot(ctx, path, 1, "example", inventory); !errors.Is(err, ErrSnapshotConflict) {
		t.Fatal(err)
	}
	c.Required = append(c.Required, "future-1")
	if err = VerifyContract(ctx, path, c); !errors.Is(err, ErrUnavailable) {
		t.Fatal(err)
	}
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	if _, err = DescribeSnapshot(cancelled, path, 1, "example", ""); !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
}
