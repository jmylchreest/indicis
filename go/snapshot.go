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
	return native.Snapshot(ctx, source, destination, generation, "", "export_snapshot")
}

// SyncSnapshot incrementally installs a verified generation from a leased
// directory or immutable pack. Use one dedicated destination per collection.
// Supply a trusted digest and keep the source stable through the call.
func SyncSnapshot(ctx context.Context, source, destination string, generation uint64, digest string) (SnapshotReport, error) {
	return native.Snapshot(ctx, source, destination, generation, digest, "sync_snapshot")
}

// VerifySnapshot checks the stored bytes reachable from a retained generation.
// Keep the source stable and compare RootDigest with a trusted value.
func VerifySnapshot(ctx context.Context, source string, generation uint64) (SnapshotReport, error) {
	return native.Snapshot(ctx, source, "", generation, "", "verify_snapshot")
}

// CreateOverlay forks one trusted plaintext snapshot into an empty private directory.
// Supply its authenticated root digest and keep the source stable during creation.
// The destination retains its own verified copy of the trusted base.
// The report describes the source. Open the new overlay at generation one.
func CreateOverlay(ctx context.Context, source, destination string, generation uint64, digest string) (SnapshotReport, error) {
	return native.Snapshot(ctx, source, destination, generation, digest, "create_overlay")
}

// PackSnapshot publishes a new immutable file for OpenSnapshot. The source
// must support leases. Authenticate the file before distributing it.
func PackSnapshot(ctx context.Context, source, destination string, generation uint64) (SnapshotReport, error) {
	return native.Snapshot(ctx, source, destination, generation, "", "pack_snapshot")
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
	h, err := native.InspectStorage(ctx, path)
	return StorageHints(h), err
}

// SearchPacked searches a trusted, pre-authorised immutable pack. Reads are
// synchronous and the caller retains ownership of the source and any mapping.
func SearchPacked(ctx context.Context, source io.ReaderAt, size int64, generation uint64, q Query, workspace uint64) (Result, error) {
	return SearchPackedWithOptions(ctx, source, size, generation, q, PackedOptions{Workspace: workspace})
}

// PackedOptions gives a single immutable range query separate workspace,
// pack table and forward window allowances, in bytes.
type PackedOptions struct{ Workspace, PackTableBytes, ReadAhead uint64 }

// SearchPackedWithOptions searches an authorised immutable source. A zero
// window uses exact reads. Require a matching native library for the hints.
func SearchPackedWithOptions(ctx context.Context, source io.ReaderAt, size int64, generation uint64, q Query, opts PackedOptions) (Result, error) {
	workspace := opts.Workspace
	if source == nil || size < 16 || generation == 0 || opts.ReadAhead > 16<<20 {
		return Result{}, ErrInvalid
	}
	if workspace == 0 {
		workspace = 4 << 20
	}
	var result struct {
		Result
		Generation uint64
	}
	if err := native.SearchPacked(ctx, source, size, generation, q.wire(), workspace, opts.PackTableBytes, opts.ReadAhead, &result); err != nil {
		return Result{}, err
	}
	if result.Generation != generation {
		return Result{}, ErrInvalid
	}
	return result.Result, nil
}
