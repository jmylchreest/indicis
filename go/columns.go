package indicis

import (
	"bytes"
	"context"
	"encoding/json"
	"unicode/utf8"
)

// ScalarKind distinguishes explicit null from an absent field.
type ScalarKind uint8

const (
	MissingScalar ScalarKind = iota
	NullScalar
	StringScalar
	NumberScalar
	BoolScalar
)

// CoverScalar stores decoded strings and exact number or boolean tokens in Text.
type CoverScalar struct {
	Kind ScalarKind
	Text string
}

// CoverColumns owns all returned data. Each column follows Keys in row order.
// Count-only requests return no keys. Next can be passed to either cover API.
type CoverColumns struct {
	Keys    []Key
	Columns map[string][]CoverScalar
	Count   uint64
	Next    json.RawMessage
}

// ReadCoverColumns selects scalar fields from a framed cover response.
// Selection affects Go decoding only. Arrays and objects in selected fields
// return ErrInvalid. Use ReadCover for structured values and older libraries.
func (c *CollectionReader) ReadCoverColumns(ctx context.Context, q CoverQuery, fields []string) (CoverColumns, error) {
	var page CoverColumns
	page.Columns = make(map[string][]CoverScalar, len(fields))
	for _, field := range fields {
		if _, ok := page.Columns[field]; ok || !utf8.ValidString(field) {
			return CoverColumns{}, ErrInvalid
		}
		page.Columns[field] = nil
	}
	err := c.readCover(ctx, q, func(data []byte) error { return (&CoverPage{}).frames(data, q.Limit, &page) })
	if err != nil {
		return CoverColumns{}, err
	}
	return page, nil
}

// Frame parsing has already checked JSON syntax and UTF-8.
func scalar(raw []byte) (CoverScalar, error) {
	v := bytes.TrimSpace(raw)
	switch v[0] {
	case 'n':
		return CoverScalar{Kind: NullScalar}, nil
	case 't', 'f':
		return CoverScalar{BoolScalar, string(v)}, nil
	case '[', '{':
		return CoverScalar{}, ErrInvalid
	case '"':
		if bytes.IndexByte(v, '\\') < 0 {
			return CoverScalar{StringScalar, string(v[1 : len(v)-1])}, nil
		}
		var s string
		if json.Unmarshal(v, &s) != nil {
			return CoverScalar{}, ErrInvalid
		}
		return CoverScalar{StringScalar, s}, nil
	default:
		return CoverScalar{NumberScalar, string(v)}, nil
	}
}
