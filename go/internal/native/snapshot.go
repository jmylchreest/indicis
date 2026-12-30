package native

import (
	"context"
	"errors"
	"io"
	"unicode/utf8"
)

var ErrSnapshotConflict = errors.New("indicis: generation already names another snapshot")

type SnapshotReport struct {
	Generation      uint64
	RootDigest      string `json:"root_digest"`
	VerifiedObjects uint64 `json:"verified_objects"`
	VerifiedBytes   uint64 `json:"verified_bytes"`
	CopiedObjects   uint64 `json:"copied_objects"`
	CopiedBytes     uint64 `json:"copied_bytes"`
}

func Snapshot(ctx context.Context, path, destination string, generation uint64, digest, action string) (SnapshotReport, error) {
	if path == "" || !utf8.ValidString(path) || generation == 0 {
		return SnapshotReport{}, ErrInvalid
	}
	if action != "verify_snapshot" && (destination == "" || !utf8.ValidString(destination)) {
		return SnapshotReport{}, ErrInvalid
	}
	if (action == "sync_snapshot" || action == "create_overlay") && len(digest) != 64 {
		return SnapshotReport{}, ErrInvalid
	}
	req := struct {
		Op          string `json:"op"`
		Action      string `json:"action"`
		Path        string `json:"path"`
		Destination string `json:"destination,omitempty"`
		Generation  uint64 `json:"generation"`
		Digest      string `json:"digest,omitempty"`
	}{"database_v1", action, path, destination, generation, digest}
	var out struct {
		SnapshotReport
		Failure string
	}
	if _, err := DatabaseCall(ctx, req, &out); err != nil {
		return SnapshotReport{}, err
	}
	if err := databaseStatus(ctx, out.Failure); err != nil {
		return SnapshotReport{}, err
	}
	if out.Generation != generation || len(out.RootDigest) != 64 || (digest != "" && out.RootDigest != digest) {
		return SnapshotReport{}, ErrInvalid
	}
	return out.SnapshotReport, nil
}

// DeviceHints reports advisory capabilities. Nil rotation means unknown.
type DeviceHints struct {
	Positioned bool
	Rotational *bool
}

// InspectStorage reports platform capabilities and optional device hints.
func InspectStorage(ctx context.Context, path string) (DeviceHints, error) {
	if path == "" || !utf8.ValidString(path) {
		return DeviceHints{}, ErrInvalid
	}
	var out DeviceHints
	_, err := DatabaseCall(ctx, map[string]string{"op": "database_v1", "action": "storage_hints", "path": path}, &out)
	return out, err
}

func SearchPacked(ctx context.Context, source io.ReaderAt, size int64, generation uint64, query any, workspace, table, window uint64, out any) error {
	req := map[string]any{"op": "database_v1", "action": "search_packed", "table_budget": table, "read_ahead": window, "size": size, "generation": generation, "query": query, "workspace": workspace}
	return ReadPacked(ctx, source, size, req, out)
}
