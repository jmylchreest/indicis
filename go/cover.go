package indicis

import (
	"context"
	"encoding/json"
	"github.com/jmylchreest/indicis/go/internal/native"
	"unicode/utf8"
)

// CoverFields selects the scalar ordering and permitted projection.
type CoverFields struct {
	Label  string   `json:"label"`
	Number string   `json:"number"`
	Select []string `json:"select"`
}

func (f *CoverFields) valid() bool {
	if f.Select == nil {
		f.Select = []string{}
	}
	for _, k := range f.Select {
		if !utf8.ValidString(k) {
			return false
		}
	}
	return f.Label != "" && f.Number != "" && utf8.ValidString(f.Label) && utf8.ValidString(f.Number)
}

// CoverQuery selects an inclusive interval. Scope identifies the host permission epoch.
// Keep cursors private to this query. Limit zero counts remaining matches.
type CoverQuery struct {
	Label   string          `json:"label"`
	Prefix  bool            `json:"prefix"`
	From    int64           `json:"from"`
	Through int64           `json:"through"`
	Scope   string          `json:"scope"`
	Cursor  json.RawMessage `json:"cursor,omitempty"`
	Limit   int             `json:"limit"`
}

// CoverPage returns ordered rows or an exact count. Next is JSON null at the end.
type CoverPage struct {
	Hits []struct {
		Namespace, ID string
		Fields        map[string]json.RawMessage
	}
	Count uint64
	Next  json.RawMessage
}

// BuildCover writes a new immutable ordered index outside the store.
func BuildCover(ctx context.Context, path, destination string, expected uint64, spec CoverFields) (string, error) {
	if path == "" || destination == "" || !utf8.ValidString(path) || !utf8.ValidString(destination) || expected == 0 || !spec.valid() {
		return "", ErrInvalid
	}
	var digest string
	_, err := native.DatabaseCall(ctx, map[string]any{"op": "database_v1", "action": "build_cover", "path": path, "expected": expected, "destination": destination, "cover": spec}, &digest)
	return digest, err
}

// AttachCover verifies a trusted index for this pre-authorised generation.
func (c *CollectionReader) AttachCover(ctx context.Context, path string, spec CoverFields, digest string) error {
	if path == "" || !utf8.ValidString(path) || !spec.valid() || len(digest) != 64 {
		return ErrInvalid
	}
	var n uint64
	return c.callQuery(ctx, "attach_cover", false, nil, &lookupRequest{Path: path, Cover: &spec, Digest: digest}, &n)
}

// ReadCover retrieves one page. Reattach after changing generations.
func (c *CollectionReader) ReadCover(ctx context.Context, q CoverQuery) (CoverPage, error) {
	if !utf8.ValidString(q.Scope) || !utf8.ValidString(q.Label) || q.Scope == "" || q.Limit < 0 || q.Limit > 10000 || q.From > q.Through {
		return CoverPage{}, ErrInvalid
	}
	var page CoverPage
	err := c.callQuery(ctx, "cover_page", false, nil, &lookupRequest{CoverQuery: &q}, &page)
	return page, err
}
