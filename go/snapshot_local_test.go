//go:build indicis_local

package indicis

import (
	"bytes"
	"context"
	"errors"
	"os"
	"path/filepath"
	"testing"
)

func TestOpenSnapshot(t *testing.T) {
	ctx := context.Background()
	path := t.TempDir()
	db, err := (NativeClient{}).CreateDatabase(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	for i, text := range []string{"original", "replacement"} {
		if _, err = db.Commit(ctx, uint64(i+1), Changes{Records: []Record{{Namespace: "ns", ID: "1", Text: text}}}); err != nil {
			t.Fatal(err)
		}
	}
	db.Close()
	for _, mode := range []Residency{ResidencyFull, ResidencyLazy, ResidencyBudgeted, ResidencyAutomatic} {
		t.Run(string(mode), func(t *testing.T) {
			r, err := OpenSnapshot(ctx, path, 2, OpenOptions{Residency: mode, Budget: 1 << 20})
			if err != nil {
				t.Fatal(err)
			}
			defer r.Close()
			if g, err := r.Refresh(ctx); err != nil || g != 2 {
				t.Fatal(g, err)
			}
			hits, _, err := r.Search(ctx, Query{Text: "original"})
			if err != nil || hits.Total != 1 {
				t.Fatal(err, hits.Total)
			}
		})
	}
	if _, err := os.Stat(filepath.Join(path, "leases")); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("unexpected lease directory", err)
	}
	pack := filepath.Join(t.TempDir(), "data.pack")
	if _, err := PackSnapshot(ctx, path, pack, 2); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(pack)
	if err != nil {
		t.Fatal(err)
	}
	if got, e := SearchPacked(ctx, bytes.NewReader(data), int64(len(data)), 2, Query{Text: "original"}, 0); e != nil || got.Total != 1 {
		t.Fatal(got, e)
	}
	r, err := OpenSnapshot(ctx, pack, 2, OpenOptions{Residency: ResidencyLazy})
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if hits, _, err := r.Search(ctx, Query{Text: "original"}); err != nil || hits.Total != 1 {
		t.Fatal(hits, err)
	}
	if _, err := OpenSnapshot(ctx, path, 0, OpenOptions{}); !errors.Is(err, ErrInvalid) {
		t.Fatal(err)
	}
	if r, err := OpenSnapshot(ctx, path, 99, OpenOptions{}); err == nil {
		r.Close()
		t.Fatal("opened missing generation")
	}
}

func TestSnapshotTransfer(t *testing.T) {
	ctx := context.Background()
	src, dst := t.TempDir(), t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, src)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	if _, err = db.Commit(ctx, 1, Changes{Records: []Record{{Namespace: "ns", ID: "1", Text: "original"}}}); err != nil {
		t.Fatal(err)
	}
	stopped, cancel := context.WithCancel(ctx)
	cancel()
	if _, err = ExportSnapshot(stopped, src, dst, 2); !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
	if _, err = ExportSnapshot(ctx, src, src, 2); !errors.Is(err, ErrInvalid) {
		t.Fatal(err)
	}
	if _, err = ExportSnapshot(ctx, src, dst, 0); !errors.Is(err, ErrInvalid) {
		t.Fatal(err)
	}
	report, err := ExportSnapshot(ctx, src, dst, 2)
	if err != nil || report.Generation != 2 || report.CopiedObjects < 2 || report.CopiedBytes == 0 || report.VerifiedBytes != report.CopiedBytes {
		t.Fatal(report, err)
	}
	retry, err := ExportSnapshot(ctx, src, dst, 2)
	if err != nil || retry.CopiedObjects != 0 || retry.CopiedBytes != 0 || retry.RootDigest != report.RootDigest {
		t.Fatal(retry, err)
	}
	verified, err := VerifySnapshot(ctx, dst, 2)
	if err != nil || verified != retry {
		t.Fatal(verified, err)
	}
	r, err := OpenSnapshot(ctx, dst, 2, OpenOptions{})
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	got, _, err := r.Search(ctx, Query{Text: "original"})
	if err != nil || got.Total != 1 {
		t.Fatal(got.Total, err)
	}
}

func TestSnapshotDestinationErrors(t *testing.T) {
	ctx := context.Background()
	src, dst := t.TempDir(), t.TempDir()
	for _, path := range []string{src, dst} {
		db, err := (NativeClient{}).CreateWriter(ctx, path)
		if err != nil {
			t.Fatal(err)
		}
		if _, err = db.Commit(ctx, 1, Changes{Records: []Record{{Namespace: "ns", ID: "1", Text: filepath.Base(path)}}}); err != nil {
			db.Close()
			t.Fatal(err)
		}
		if path == dst {
			if _, err = ExportSnapshot(ctx, src, dst, 2); !errors.Is(err, ErrBusy) {
				db.Close()
				t.Fatal(err)
			}
		}
		db.Close()
	}
	if _, err := ExportSnapshot(ctx, src, dst, 2); !errors.Is(err, ErrSnapshotConflict) {
		t.Fatal(err)
	}
}

func TestPrivateOverlay(t *testing.T) {
	ctx := context.Background()
	src, dst := t.TempDir(), t.TempDir()
	db, err := (NativeClient{}).CreateWriter(ctx, src)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	if _, err = db.Commit(ctx, 1, Changes{Records: []Record{{Namespace: "ns", ID: "a", Text: "base"}, {Namespace: "ns", ID: "b", Text: "base"}}}); err != nil {
		t.Fatal(err)
	}
	verified, err := VerifySnapshot(ctx, src, 2)
	if err != nil {
		t.Fatal(err)
	}
	stopped, stop := context.WithCancel(ctx)
	stop()
	if _, err = CreateOverlay(stopped, src, dst, 2, verified.RootDigest); !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
	if _, err = CreateOverlay(ctx, src, dst, 2, ""); !errors.Is(err, ErrInvalid) {
		t.Fatal(err)
	}
	report, err := CreateOverlay(ctx, src, dst, 2, verified.RootDigest)
	if err != nil || report.RootDigest != verified.RootDigest || report.CopiedObjects <= 1 {
		t.Fatal(report, err)
	}
	if _, err = CreateOverlay(ctx, src, dst, 2, verified.RootDigest); !errors.Is(err, ErrSnapshotConflict) {
		t.Fatal(err)
	}
	local, err := OpenWriter(ctx, dst)
	if err != nil {
		t.Fatal(err)
	}
	defer local.Close()
	if _, err = local.Commit(ctx, 1, Changes{Records: []Record{{Namespace: "ns", ID: "a", Text: "private"}}, Delete: []Key{{Namespace: "ns", ID: "b"}}}); err != nil {
		t.Fatal(err)
	}
	s, err := local.Compact(ctx, CompactionBudget{Buckets: 1, Bytes: 1 << 20, Force: true})
	if err != nil || s.Generation != 3 || s.Buckets != 1 {
		t.Fatal(s, err)
	}
	local.Close()
	reader, err := OpenSnapshot(ctx, dst, 3, OpenOptions{Residency: ResidencyLazy})
	if err != nil {
		t.Fatal(err)
	}
	defer reader.Close()
	for text, total := range map[string]int{"base": 0, "private": 1} {
		got, _, err := reader.Search(ctx, Query{Text: text})
		if err != nil || int(got.Total) != total {
			t.Fatal(text, got.Total, err)
		}
	}
	base, _, err := db.Search(ctx, Query{Text: "base"})
	if err != nil || base.Total != 2 {
		t.Fatal(base.Total, err)
	}
}
