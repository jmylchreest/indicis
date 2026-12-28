package indicis

import (
	"context"
	"encoding/binary"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

type wireFrame []byte

func (f *wireFrame) size() (uint32, bool) {
	if len(*f) < 4 {
		return 0, false
	}
	n := binary.LittleEndian.Uint32(*f)
	*f = (*f)[4:]
	return n, true
}

func (f *wireFrame) part() []byte {
	n, ok := f.size()
	if !ok || uint64(n) > uint64(len(*f)) {
		return nil
	}
	v := (*f)[:n]
	*f = (*f)[n:]
	return v
}

// StringProjection distinguishes absent rows, missing fields, null and empty text.
type StringProjection struct {
	Found, Present, Null bool
	Value                string
}

// LookupStrings projects one text field in key order using a binary response.
// Missing and denied rows both have Found=false. Non-text values fail the batch.
// Requires a native build with the lookup_strings action.
func (c *CollectionReader) LookupStrings(ctx context.Context, keys []Key, field string) ([]StringProjection, uint64, error) {
	req, err := batchRequest(keys, []string{field})
	if err != nil || field == "" {
		return nil, 0, ErrInvalid
	}
	var values []StringProjection
	var gen uint64
	decode := native.ResponseDecoder(func(data []byte) error {
		var err error
		values, gen, err = decodeStrings(data, len(keys))
		return err
	})
	if err = c.callQuery(ctx, "lookup_strings", false, nil, req, decode); err != nil {
		return nil, 0, err
	}
	return values, gen, nil
}

func decodeStrings(data []byte, n int) ([]StringProjection, uint64, error) {
	if len(data) < 17 || string(data[:5]) != "ISTR1" {
		return nil, 0, ErrInvalid
	}
	gen := binary.LittleEndian.Uint64(data[5:])
	f := wireFrame(data[13:])
	count, ok := f.size()
	if !ok || gen == 0 || uint64(count) != uint64(n) || n > len(f) {
		return nil, 0, ErrInvalid
	}
	out := make([]StringProjection, n)
	for i := range out {
		if len(f) == 0 {
			return nil, 0, ErrInvalid
		}
		tag := f[0]
		f = f[1:]
		if tag > 3 {
			return nil, 0, ErrInvalid
		}
		out[i] = StringProjection{Found: tag != 0, Present: tag >= 2, Null: tag == 2}
		if tag == 3 {
			v := f.part()
			if v == nil || !utf8.Valid(v) {
				return nil, 0, ErrInvalid
			}
			out[i].Value = string(v)
		}
	}
	if len(f) > 0 {
		return nil, 0, ErrInvalid
	}
	return out, gen, nil
}
