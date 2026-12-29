//go:build indicis_local

package indicis

import (
	"context"
	"fmt"
	"slices"
	"testing"
)

func TestConfigureCompactColumns(t *testing.T) {
	ctx := context.Background()
	caps, err := SnapshotCapabilities(ctx)
	if err != nil || !slices.Contains(caps, "irb7") {
		t.Fatal(caps, err)
	}
	path := t.TempDir()
	if err := ConfigureCompactColumns(ctx, path, true); err != nil {
		t.Fatal(err)
	}
	writer, err := (NativeClient{}).CreateWriter(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer writer.Close()
	var edits Changes
	for i := 0; i < 512; i++ {
		edits.Records = append(edits.Records, Record{Namespace: "ns", ID: fmt.Sprintf("k%05d", i), Text: "common", Fields: map[string]string{"class": "symbol"}})
	}
	if _, err = writer.Commit(ctx, 1, edits); err != nil {
		t.Fatal(err)
	}
	writer.Close()
	if err = ConfigureCompactColumns(ctx, path, false); err != nil {
		t.Fatal(err)
	}
	snap, err := DescribeSnapshot(ctx, path, 2, "test", "")
	if err != nil || !slices.Contains(snap.Required, "irb7") {
		t.Fatal(snap.Required, err)
	}
	if err = VerifyContract(ctx, path, snap); err != nil {
		t.Fatal(err)
	}
	db, err := OpenDatabase(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	hits, _, err := db.Search(ctx, Query{Text: "common"})
	if err != nil || hits.Total != 512 {
		t.Fatal(hits.Total, err)
	}
}
