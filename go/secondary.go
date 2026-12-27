package indicis

import (
	"context"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// SecondaryFields selects a keyword, a numeric interval, or both.
type SecondaryFields struct {
	Keyword string `json:"keyword"`
	Numeric string `json:"numeric"`
}

func (s SecondaryFields) valid() bool {
	return (s.Keyword != "" || s.Numeric != "") && utf8.ValidString(s.Keyword) && utf8.ValidString(s.Numeric)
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
	if expected == 0 || path == "" || !utf8.ValidString(path) {
		return 0, nil, ErrInvalid
	}
	var reply struct {
		Generation uint64
		Digests    []string
		Failure    string
	}
	req := map[string]any{"op": "database_v1", "action": action, "path": path, "expected": expected, "changes": changes}
	if rows > 0 {
		req["rows"] = rows
	} else {
		req["outputs"] = outputs
	}
	if _, err := native.DatabaseCall(ctx, req, &reply); err != nil {
		return 0, nil, err
	}
	switch reply.Failure {
	case "busy":
		return 0, nil, ErrBusy
	case "stale":
		return 0, nil, ErrStaleGeneration
	}
	if reply.Failure != "" || reply.Generation == 0 || reply.Generation != expected+1 || len(reply.Digests) != len(outputs) {
		return 0, nil, ErrInvalid
	}
	for _, digest := range reply.Digests {
		if len(digest) != 64 {
			return 0, nil, ErrInvalid
		}
	}
	return reply.Generation, reply.Digests, nil
}
