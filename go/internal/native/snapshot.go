package native

import (
	"context"
	"errors"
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

func Snapshot(ctx context.Context, path, destination string, generation uint64, digest string, pack bool) (SnapshotReport, error) {
	req := struct {
		Op          string `json:"op"`
		Action      string `json:"action"`
		Path        string `json:"path"`
		Destination string `json:"destination,omitempty"`
		Generation  uint64 `json:"generation"`
		Digest      string `json:"digest,omitempty"`
	}{"database_v1", "verify_snapshot", path, destination, generation, digest}
	if pack {
		req.Action = "pack_snapshot"
	} else if digest != "" {
		req.Action = "create_overlay"
	} else if destination != "" {
		req.Action = "export_snapshot"
	}
	var out struct {
		SnapshotReport
		Failure string
	}
	if _, err := DatabaseCall(ctx, req, &out); err != nil {
		return SnapshotReport{}, err
	}
	switch out.Failure {
	case "busy":
		return SnapshotReport{}, ErrBusy
	case "conflict":
		return SnapshotReport{}, ErrSnapshotConflict
	case "":
		if out.Generation == generation && len(out.RootDigest) == 64 {
			return out.SnapshotReport, nil
		}
	}
	return SnapshotReport{}, ErrInvalid
}
