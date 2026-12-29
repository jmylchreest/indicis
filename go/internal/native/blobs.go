package native

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"sort"
	"strconv"
)

// Blobs uses numeric arrays only for explicit JSON interchange. The storage
// adapter detaches these fields before encoding any batch metadata.
type Blobs map[string][]byte

func (b Blobs) MarshalJSON() ([]byte, error) {
	fields := make(map[string]json.RawMessage, len(b))
	for name, data := range b {
		a := []byte{'['}
		for i, v := range data {
			if i != 0 {
				a = append(a, ',')
			}
			a = strconv.AppendUint(a, uint64(v), 10)
		}
		fields[name] = append(a, ']')
	}
	return json.Marshal(fields)
}

// Reject strings and nulls. Go otherwise treats Base64 strings as byte slices
// and null array elements as zeroes, which changes the Rust wire contract.
func (b *Blobs) UnmarshalJSON(data []byte) error {
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(data, &fields); err != nil || fields == nil {
		return ErrInvalid
	}
	out := make(Blobs, len(fields))
	for name, a := range fields {
		var v []byte
		if len(a) == 0 || a[0] != '[' || bytes.Contains(a, []byte("null")) || json.Unmarshal(a, &v) != nil {
			return ErrInvalid
		}
		out[name] = v
	}
	if _, err := out.Size(); err != nil {
		return err
	}
	*b = out
	return nil
}

type BlobRow struct {
	Index  int
	Fields Blobs
}

func (b Blobs) Size() (int, error) {
	if len(b) > 256 {
		return 0, ErrLimit
	}
	payload, n := 0, 0
	for name, data := range b {
		if len(name) == 0 || len(name) > 256 {
			return 0, ErrInvalid
		}
		if len(data) > 1<<20-payload {
			return 0, ErrLimit
		}
		payload += len(data)
		n += 12 + len(name) + len(data)
	}
	return n, nil
}

// Frame carries sparse rows separately from the existing request schema.
// All data remains borrowed until the synchronous exchange copies it.
type Frame struct {
	Metadata any
	Rows     []BlobRow
	Limit    int
}

func MarshalRequest(request any) ([]byte, error) {
	f, ok := request.(Frame)
	if !ok {
		return json.Marshal(request)
	}
	metadata, err := json.Marshal(f.Metadata)
	if err != nil || len(f.Rows) == 0 {
		return metadata, err
	}
	defer clear(metadata)
	if f.Limit == 0 {
		f.Limit = 512 << 20
	}
	n := 0
	for _, row := range f.Rows {
		size, err := row.Fields.Size()
		if err != nil {
			return nil, err
		}
		if size > f.Limit-n-12-len(metadata) {
			return nil, ErrLimit
		}
		n += size
	}
	out := make([]byte, 0, 12+n+len(metadata))
	out = append(out, "IBLB0001"...)
	out = binary.LittleEndian.AppendUint32(out, uint32(n))
	var names []string
	for _, row := range f.Rows {
		names = names[:0]
		for name := range row.Fields {
			names = append(names, name)
		}
		sort.Strings(names)
		for _, name := range names {
			out = binary.LittleEndian.AppendUint32(out, uint32(row.Index))
			out = appendField(out, []byte(name))
			out = appendField(out, row.Fields[name])
		}
	}
	return append(out, metadata...), nil
}
