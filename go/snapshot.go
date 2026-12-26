package indicis

import (
	"context"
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
	return native.Snapshot(ctx, source, destination, generation, "")
}

// VerifySnapshot checks the stored bytes reachable from a retained generation.
// Keep the source stable and compare RootDigest with a trusted value.
func VerifySnapshot(ctx context.Context, source string, generation uint64) (SnapshotReport, error) {
	if source == "" || !utf8.ValidString(source) || generation == 0 {
		return SnapshotReport{}, ErrInvalid
	}
	return native.Snapshot(ctx, source, "", generation, "")
}

// CreateOverlay forks one trusted plaintext snapshot into an empty private directory.
// Supply its authenticated root digest and keep the source stable during creation.
// Both directories must be trusted and on one filesystem with hard link support.
// The report describes the source. Open the new overlay at generation one.
func CreateOverlay(ctx context.Context, source, destination string, generation uint64, digest string) (SnapshotReport, error) {
	if source == "" || destination == "" || !utf8.ValidString(source) || !utf8.ValidString(destination) || generation == 0 || len(digest) != 64 {
		return SnapshotReport{}, ErrInvalid
	}
	return native.Snapshot(ctx, source, destination, generation, digest)
}
