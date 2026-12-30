package indicis

import (
	"context"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// SecondaryFields selects a keyword, a numeric interval, or both. The zero
// value builds a primary key locator for batched record reads.
type SecondaryFields struct {
	Keyword string `json:"keyword"`
	Numeric string `json:"numeric"`
}

func (s SecondaryFields) valid() bool {
	return utf8.ValidString(s.Keyword) && utf8.ValidString(s.Numeric)
}

// BuildSecondary creates a new immutable file under the exclusive writer lease.
// Authenticate the digest and specification before attaching the file.
func BuildSecondary(ctx context.Context, path, destination string, expected uint64, spec SecondaryFields) (string, error) {
	if path == "" || destination == "" || expected == 0 || !utf8.ValidString(path) || !utf8.ValidString(destination) || !spec.valid() {
		return "", ErrInvalid
	}
	var digest string
	_, err := native.DatabaseCall(ctx, map[string]any{"op": "database_v1", "action": "build_secondary", "path": path, "destination": destination, "expected": expected, "spec": spec}, &digest)
	if err != nil {
		return "", err
	}
	if len(digest) != 64 {
		return "", ErrInvalid
	}
	return digest, nil
}

// AttachSecondary verifies a trusted field index for the pinned paged reader.
// Keep the file immutable until the reader advances to another generation or closes.
func (c *CollectionReader) AttachSecondary(ctx context.Context, path string, spec SecondaryFields, digest string) error {
	if path == "" || !utf8.ValidString(path) || len(digest) != 64 || !spec.valid() {
		return ErrInvalid
	}
	var generation uint64
	if err := c.callQuery(ctx, "attach_secondary", false, nil, &lookupRequest{Path: path, Spec: &spec, Digest: digest}, &generation); err != nil {
		return err
	}
	if generation == 0 {
		return ErrInvalid
	}
	return nil
}

// IndexOutput specifies a new immutable destination. Previous and Digest
// must both be supplied when reusing postings from the expected generation.
type IndexOutput struct {
	Destination string          `json:"destination"`
	Fields      SecondaryFields `json:"fields"`
	Previous    string          `json:"previous,omitempty"`
	Digest      string          `json:"digest,omitempty"`
}

// CommitIndexed syncs field files before publishing a new v4 head. The returned
// digests follow output order. Retry with fresh destinations after uncertain I/O.
func CommitIndexed(ctx context.Context, path string, expected uint64, changes Changes, outputs []IndexOutput) (uint64, []string, error) {
	if len(outputs) == 0 {
		return 0, nil, ErrInvalid
	}
	for _, out := range outputs {
		if !out.Fields.valid() || out.Destination == "" || !utf8.ValidString(out.Destination) || !utf8.ValidString(out.Previous) || (out.Previous == "") != (out.Digest == "") || out.Digest != "" && len(out.Digest) != 64 {
			return 0, nil, ErrInvalid
		}
	}
	return commitOutputs(ctx, "commit_indexed", path, expected, changes, outputs, 0)
}

// CommitRangesWithLeafRows splits touched leaves above the requested row count.
func CommitRangesWithLeafRows(ctx context.Context, path string, expected uint64, changes Changes, rows int) (uint64, error) {
	if rows < 1 || rows > 4096 {
		return 0, ErrInvalid
	}
	n, _, err := commitOutputs(ctx, "commit_split", path, expected, changes, nil, rows)
	return n, err
}

func commitOutputs(ctx context.Context, action, path string, expected uint64, changes Changes, outputs []IndexOutput, rows int) (uint64, []string, error) {
	if expected == 0 || path == "" || !utf8.ValidString(path) || !changes.validText() {
		return 0, nil, ErrInvalid
	}
	return native.ApplyRanges(ctx, action, path, expected, changes.frame(), outputs, len(outputs), rows)
}

// PageLayout controls physical packing inside each v4 routing leaf.
type PageLayout struct {
	Bytes   int    `json:"bytes"`
	Cluster string `json:"cluster"`
	Number  string `json:"number"`
}

// ConfigurePages sets local hints for subsequent writes. A zero value restores ordinary packing.
func ConfigurePages(ctx context.Context, path string, pages PageLayout) error {
	if path == "" || !utf8.ValidString(path) || !pages.validLayout() {
		return ErrInvalid
	}
	var ok bool
	_, err := native.DatabaseCall(ctx, map[string]any{"op": "database_v1", "action": "configure_pages", "path": path, "pages": pages}, &ok)
	if err == nil && !ok {
		return ErrInvalid
	}
	return err
}

// ConfigureCompactColumns enables adaptive IRB7 string columns for subsequent
// writes. Upgrade readers first. Disabling leaves existing blocks untouched.
func ConfigureCompactColumns(ctx context.Context, path string, enabled bool) error {
	if path == "" || !utf8.ValidString(path) {
		return ErrInvalid
	}
	var ok bool
	_, err := native.DatabaseCall(ctx, map[string]any{"op": "database_v1", "action": "configure_compact_columns", "path": path, "enabled": enabled}, &ok)
	if err == nil && !ok {
		return ErrInvalid
	}
	return err
}

// ConfigureBlockRows sets the compressed block row cap for future file-backed bucket and range writes.
func ConfigureBlockRows(ctx context.Context, path string, rows int) error {
	if path == "" || !utf8.ValidString(path) || rows < 1 || rows > 4096 {
		return ErrInvalid
	}
	var ok bool
	_, err := native.DatabaseCall(ctx, map[string]any{"op": "database_v1", "action": "configure_block_rows", "path": path, "rows": rows}, &ok)
	if err == nil && !ok {
		return ErrInvalid
	}
	return err
}

// CommitSharded publishes changes after refreshing the requested immutable
// shards. Include SecondaryFields{} for key lookups. Returns generation and
// number of rebuilt parts. Retain old shards while readers are pinned.
func CommitSharded(ctx context.Context, path, directory string, expected uint64, changes Changes, specs []SecondaryFields) (uint64, int, error) {
	if path == "" || directory == "" || !utf8.ValidString(path) || !utf8.ValidString(directory) || expected == 0 || !changes.validText() || len(specs) == 0 {
		return 0, 0, ErrInvalid
	}
	for _, spec := range specs {
		if !spec.valid() {
			return 0, 0, ErrInvalid
		}
	}
	return native.CommitSharded(ctx, path, directory, expected, changes.frame(), specs)
}

// BuildShards fills missing per-root indexes in a trusted external directory.
func BuildShards(ctx context.Context, path, directory string, expected uint64, spec SecondaryFields) (int, error) {
	if path == "" || directory == "" || expected == 0 || !utf8.ValidString(path) || !utf8.ValidString(directory) || !spec.valid() {
		return 0, ErrInvalid
	}
	var n int
	_, err := native.DatabaseCall(ctx, map[string]any{"op": "database_v1", "action": "build_shards", "path": path, "destination": directory, "expected": expected, "spec": spec}, &n)
	return n, err
}

// AttachShards verifies a complete index in a trusted immutable directory.
func (c *CollectionReader) AttachShards(ctx context.Context, path string, spec SecondaryFields) error {
	if path == "" || !utf8.ValidString(path) || !spec.valid() {
		return ErrInvalid
	}
	var generation uint64
	return c.callQuery(ctx, "attach_shards", false, nil, &lookupRequest{Path: path, Spec: &spec}, &generation)
}

// WalReceipt describes the pending checkpoint. RecoverRanges publishes it.
type WalReceipt struct{ Generation, Bytes, Batches uint64 }

// AppendRanges durably stages an ordered batch subject to cumulative limits.
func AppendRanges(ctx context.Context, path string, expected uint64, changes Changes, maxBytes, maxBatches uint64) (WalReceipt, error) {
	if path == "" || !utf8.ValidString(path) || expected == 0 || maxBytes == 0 || maxBatches == 0 || !changes.validText() {
		return WalReceipt{}, ErrInvalid
	}
	r, err := native.AppendRanges(ctx, path, expected, changes.frame(), maxBytes, maxBatches)
	return WalReceipt(r), err
}

// SetFrequencyScratch uses external sorting for exact frequency counts on
// non-distinct paged top hits. Use a private directory with sufficient
// space for matching text and merge runs. An empty path restores memory mode.
func (c *CollectionReader) SetFrequencyScratch(ctx context.Context, path string) error {
	if !utf8.ValidString(path) {
		return ErrInvalid
	}
	var ok bool
	if err := c.callQuery(ctx, "frequency_scratch", false, nil, &lookupRequest{Path: path}, &ok); err != nil {
		return err
	}
	if !ok {
		return ErrInvalid
	}
	return nil
}
