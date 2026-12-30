package indicis

import (
	"bytes"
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
	return lookupColumn(c, ctx, keys, field, "lookup_strings", decodeStrings, nil)
}

// ByteProjection owns its payload independently of the reader and other results.
// Use the flags to distinguish absent rows, missing fields, null and empty bytes.
type ByteProjection struct {
	Found, Present, Null bool
	Value                []byte
}

// LookupBytes projects one opaque field in key order, including duplicates.
// Missing and denied rows both have Found=false. Non-byte values fail the batch.
func (c *CollectionReader) LookupBytes(ctx context.Context, keys []Key, field string) ([]ByteProjection, uint64, error) {
	return lookupColumn(c, ctx, keys, field, "lookup_bytes", decodeBytes, nil)
}

// LookupBytesWithTimings adds gate, transport and paged counters to one binary
// batch projection. It requires a native build with lookup_bytes_diagnostics.
// Full readers return timings and generation without page counters.
func (c *CollectionReader) LookupBytesWithTimings(ctx context.Context, keys []Key, field string) ([]ByteProjection, ReaderDiagnostics, error) {
	var d ReaderDiagnostics
	values, generation, err := lookupColumn(c, ctx, keys, field, "lookup_bytes_diagnostics", decodeBytes, &d)
	if err != nil {
		return nil, ReaderDiagnostics{}, err
	}
	d.Generation = generation
	d.Residency = c.residency
	return values, d, nil
}

func lookupColumn[T any](c *CollectionReader, ctx context.Context, keys []Key, field, action string, parse func([]byte, int) ([]T, uint64, error), d *ReaderDiagnostics) ([]T, uint64, error) {
	req, err := batchRequest(keys, []string{field})
	if err != nil || field == "" {
		return nil, 0, ErrInvalid
	}
	req.IOCounters = d != nil
	var values []T
	var gen uint64
	decode := native.ResponseDecoder(func(data []byte) error {
		var err error
		if d != nil {
			pages, frame, e := native.ProjectionCounters(data)
			if e != nil {
				return e
			}
			if c.residency != ResidencyFull {
				d.Paged = (*PagedDiagnostics)(&pages)
			}
			data = frame
		}
		values, gen, err = parse(data, len(keys))
		return err
	})
	if err = c.callQueryTimed(ctx, action, false, nil, req, decode, d); err != nil {
		return nil, 0, err
	}
	return values, gen, nil
}

func decodeStrings(data []byte, n int) ([]StringProjection, uint64, error) {
	return decodeColumn(data, n, "ISTR1", func(tag byte, v []byte) (StringProjection, bool) {
		return StringProjection{Found: tag != 0, Present: tag >= 2, Null: tag == 2, Value: string(v)}, utf8.Valid(v)
	})
}

func decodeBytes(data []byte, n int) ([]ByteProjection, uint64, error) {
	return decodeColumn(data, n, "IBYT1", func(tag byte, v []byte) (ByteProjection, bool) {
		return ByteProjection{Found: tag != 0, Present: tag >= 2, Null: tag == 2, Value: bytes.Clone(v)}, true
	})
}

func decodeColumn[T any](data []byte, n int, magic string, project func(byte, []byte) (T, bool)) ([]T, uint64, error) {
	if len(data) < 17 || string(data[:5]) != magic {
		return nil, 0, ErrInvalid
	}
	gen := binary.LittleEndian.Uint64(data[5:])
	f := wireFrame(data[13:])
	count, ok := f.size()
	if !ok || gen == 0 || uint64(count) != uint64(n) || n > len(f) {
		return nil, 0, ErrInvalid
	}
	out := make([]T, n)
	for i := range out {
		if len(f) == 0 {
			return nil, 0, ErrInvalid
		}
		tag := f[0]
		f = f[1:]
		if tag > 3 {
			return nil, 0, ErrInvalid
		}
		var v []byte
		if tag == 3 {
			v = f.part()
			if v == nil {
				return nil, 0, ErrInvalid
			}
		}
		out[i], ok = project(tag, v)
		if !ok {
			return nil, 0, ErrInvalid
		}
	}
	if len(f) > 0 {
		return nil, 0, ErrInvalid
	}
	return out, gen, nil
}
