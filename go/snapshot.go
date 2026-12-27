package indicis

import (
	"context"
	"io"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// ErrSnapshotConflict means the destination conflicts with the requested snapshot or overlay.
var ErrSnapshotConflict = native.ErrSnapshotConflict

// SnapshotReport counts verified references and newly copied objects, including the manifest.
// RootDigest is the lowercase SHA-256 of the resolved commit.
type SnapshotReport = native.SnapshotReport

// ExportSnapshot pins generation and copies it into a dedicated existing directory.
// Retry with the same destination to reuse verified objects. The source must support leases.
// Requires a native library with snapshot export support.
func ExportSnapshot(ctx context.Context, source, destination string, generation uint64) (SnapshotReport, error) {
	if source == "" || destination == "" || !utf8.ValidString(source) || !utf8.ValidString(destination) || generation == 0 {
		return SnapshotReport{}, ErrInvalid
	}
	return native.Snapshot(ctx, source, destination, generation, "", false)
}

// VerifySnapshot checks the stored bytes reachable from a retained generation.
// Keep the source stable and compare RootDigest with a trusted value.
func VerifySnapshot(ctx context.Context, source string, generation uint64) (SnapshotReport, error) {
	if source == "" || !utf8.ValidString(source) || generation == 0 {
		return SnapshotReport{}, ErrInvalid
	}
	return native.Snapshot(ctx, source, "", generation, "", false)
}

// CreateOverlay forks one trusted plaintext snapshot into an empty private directory.
// Supply its authenticated root digest and keep the source stable during creation.
// Both directories must be trusted and on one filesystem with hard link support.
// The report describes the source. Open the new overlay at generation one.
func CreateOverlay(ctx context.Context, source, destination string, generation uint64, digest string) (SnapshotReport, error) {
	if source == "" || destination == "" || !utf8.ValidString(source) || !utf8.ValidString(destination) || generation == 0 || len(digest) != 64 {
		return SnapshotReport{}, ErrInvalid
	}
	return native.Snapshot(ctx, source, destination, generation, digest, false)
}

// PackSnapshot publishes a new immutable file for OpenSnapshot. The source
// must support leases. Authenticate the file before distributing it.
func PackSnapshot(ctx context.Context, source, destination string, generation uint64) (SnapshotReport, error) {
	if source == "" || destination == "" || !utf8.ValidString(source) || !utf8.ValidString(destination) || generation == 0 {
		return SnapshotReport{}, ErrInvalid
	}
	return native.Snapshot(ctx, source, destination, generation, "", true)
}

// StorageHints reports advisory capabilities. Nil rotation means unknown.
type StorageHints struct {
	Positioned bool
	Rotational *bool
}

// InspectStorage reports platform capabilities and optional device hints.
func InspectStorage(ctx context.Context, path string) (StorageHints, error) {
	if path == "" || !utf8.ValidString(path) {
		return StorageHints{}, ErrInvalid
	}
	var out StorageHints
	_, err := native.DatabaseCall(ctx, map[string]string{"op": "database_v1", "action": "storage_hints", "path": path}, &out)
	return out, err
}

// SearchPacked searches a trusted, pre-authorised immutable pack. Reads are
// synchronous and the caller retains ownership of the source and any mapping.
func SearchPacked(ctx context.Context, source io.ReaderAt, size int64, generation uint64, q Query, workspace uint64) (Result, error) {
	if source == nil || size < 16 || generation == 0 {
		return Result{}, ErrInvalid
	}
	if workspace == 0 {
		workspace = 4 << 20
	}
	req := map[string]any{"op": "database_v1", "action": "search_packed", "size": size, "generation": generation, "query": q.wire(), "workspace": workspace}
	var result struct {
		Result
		Generation uint64
	}
	if err := native.ReadPacked(ctx, source, size, req, &result); err != nil {
		return Result{}, err
	}
	if result.Generation != generation {
		return Result{}, ErrInvalid
	}
	return result.Result, nil
}
