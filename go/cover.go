package indicis

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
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
	return buildCover(ctx, "build_cover", path, destination, expected, spec, nil)
}

// UpdateCover reuses unchanged roots from a retained generation and trusted cover.
func UpdateCover(ctx context.Context, path, destination string, expected uint64, spec CoverFields, generation uint64, previous, digest string) (string, error) {
	if generation == 0 || generation >= expected || previous == "" || !utf8.ValidString(previous) || len(digest) != 64 {
		return "", ErrInvalid
	}
	return buildCover(ctx, "build_cover", path, destination, expected, spec, []any{generation, previous, digest})
}

// BuildCompactCover writes a compact immutable ordered index outside the store.
func BuildCompactCover(ctx context.Context, path, destination string, expected uint64, spec CoverFields) (string, error) {
	return buildCover(ctx, "build_compact_cover", path, destination, expected, spec, nil)
}

// UpdateCompactCover reuses unchanged roots from a retained generation and trusted cover.
func UpdateCompactCover(ctx context.Context, path, destination string, expected uint64, spec CoverFields, generation uint64, previous, digest string) (string, error) {
	if generation == 0 || generation >= expected || previous == "" || !utf8.ValidString(previous) || len(digest) != 64 {
		return "", ErrInvalid
	}
	return buildCover(ctx, "build_compact_cover", path, destination, expected, spec, []any{generation, previous, digest})
}
func buildCover(ctx context.Context, action string, path, destination string, expected uint64, spec CoverFields, previous []any) (string, error) {
	if path == "" || destination == "" || !utf8.ValidString(path) || !utf8.ValidString(destination) || expected == 0 || !spec.valid() {
		return "", ErrInvalid
	}
	var digest string
	_, err := native.DatabaseCall(ctx, map[string]any{"op": "database_v1", "action": action, "path": path, "expected": expected, "destination": destination, "cover": spec, "previous": previous}, &digest)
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
	var page CoverPage
	err := c.readCover(ctx, q, func(data []byte) error { return page.decode(data, q.Limit) })
	if err != nil {
		return CoverPage{}, err
	}
	return page, nil
}
func (c *CollectionReader) readCover(ctx context.Context, q CoverQuery, decode native.ResponseDecoder) error {
	if !utf8.ValidString(q.Scope) || !utf8.ValidString(q.Label) || q.Scope == "" || q.Limit < 0 || q.Limit > 10000 || q.From > q.Through {
		return ErrInvalid
	}
	return c.callQuery(ctx, "cover_page", false, nil, &lookupRequest{CoverQuery: &q, Frames: true}, decode)
}
func (p *CoverPage) decode(data []byte, limit int) error {
	if !bytes.HasPrefix(data, []byte("ICPG1")) {
		return json.Unmarshal(data, p)
	}
	return p.frames(data, limit, nil)
}
func (p *CoverPage) frames(data []byte, limit int, cols *CoverColumns) error {
	if len(data) < 17 || string(data[:5]) != "ICPG1" {
		return ErrInvalid
	}
	p.Count = binary.LittleEndian.Uint64(data[5:])
	n := binary.LittleEndian.Uint32(data[13:])
	if uint64(n) > uint64(limit) || limit != 0 && uint64(n) != p.Count {
		return ErrInvalid
	}
	data = data[17:]
	readSize := func() (uint32, bool) {
		if len(data) < 4 {
			return 0, false
		}
		size := binary.LittleEndian.Uint32(data)
		data = data[4:]
		return size, true
	}
	read := func() []byte {
		size, ok := readSize()
		if !ok || uint64(size) > uint64(len(data)) {
			return nil
		}
		part := data[:size]
		data = data[size:]
		return part
	}
	cursor := read()
	if !json.Valid(cursor) {
		return ErrInvalid
	}
	p.Next = bytes.Clone(cursor)
	var seen map[string]*uint32
	if cols != nil {
		cols.Next, cols.Count = p.Next, p.Count
		cols.Keys = make([]Key, n)
		seen = make(map[string]*uint32)
		for name := range cols.Columns {
			cols.Columns[name] = make([]CoverScalar, n)
		}
	} else {
		p.Hits = make([]struct {
			Namespace, ID string
			Fields        map[string]json.RawMessage
		}, n)
	}
	for i := uint32(0); i < n; i++ {
		ns, id := read(), read()
		count, ok := readSize()
		if !ok || len(ns) == 0 || len(id) == 0 || !utf8.Valid(ns) || !utf8.Valid(id) || uint64(count) > uint64(len(data)/9) {
			return ErrInvalid
		}
		if cols != nil {
			cols.Keys[i] = Key{string(ns), string(id)}
		} else {
			hit := &p.Hits[i]
			hit.Namespace, hit.ID = string(ns), string(id)
			hit.Fields = make(map[string]json.RawMessage, min(count, 64))
		}
		for j := uint32(0); j < count; j++ {
			key, v := read(), read()
			if key == nil || !utf8.Valid(key) || !utf8.Valid(v) || !json.Valid(v) {
				return ErrInvalid
			}
			if cols == nil {
				p.Hits[i].Fields[string(key)] = bytes.Clone(v)
				continue
			}
			last := seen[string(key)]
			if last == nil {
				last = new(uint32)
				seen[string(key)] = last
			}
			if *last == i+1 {
				return ErrInvalid
			}
			*last = i + 1
			if column, ok := cols.Columns[string(key)]; ok {
				value, err := scalar(v)
				if err != nil {
					return err
				}
				column[i] = value
			}
		}
		if cols == nil && uint32(len(p.Hits[i].Fields)) != count {
			return ErrInvalid
		}
	}
	if len(data) != 0 {
		return ErrInvalid
	}
	return nil
}
