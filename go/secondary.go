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
