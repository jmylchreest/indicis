package native

import (
	"context"
	"encoding/binary"
	"strconv"
	"time"
	"unicode/utf8"
)

type LoadRow struct {
	Tags      map[string][]string  `json:"tags,omitempty"`
	Metrics   map[string][]int64   `json:"metrics,omitempty"`
	Nulls     []string             `json:"nulls,omitempty"`
	Namespace string               `json:"namespace"`
	ID        string               `json:"id"`
	Text      string               `json:"text"`
	Time      int64                `json:"time,omitempty"`
	Fields    map[string]string    `json:"fields,omitempty"`
	Numbers   map[string]int64     `json:"numbers,omitempty"`
	Blobs     Blobs                `json:"blobs,omitempty"`
	Vectors   map[string][]float32 `json:"vectors,omitempty"`
}

type LoadStats struct {
	Bytes    uint64
	Frames   uint32
	DecodeNS uint64 `json:"decode_ns"`
	BuildNS  uint64 `json:"build_ns"`
	Timing
}

const maxFrame = 16 << 20

func appendField(dst, value []byte) []byte {
	dst = binary.LittleEndian.AppendUint32(dst, uint32(len(value)))
	return append(dst, value...)
}

// encoding/json silently replaces invalid UTF-8. Reject it before either
// transport can change an identifier, field name or filter value.
func validNames[T any](values map[string]T) bool {
	for name := range values {
		if !utf8.ValidString(name) {
			return false
		}
	}
	return true
}
func (row LoadRow) ValidText() bool {
	if !utf8.ValidString(row.Namespace) || !utf8.ValidString(row.ID) || !utf8.ValidString(row.Text) || !validNames(row.Blobs) || !validNames(row.Vectors) || !validNames(row.Metrics) || !validNames(row.Numbers) {
		return false
	}
	for key, value := range row.Fields {
		if !utf8.ValidString(key) || !utf8.ValidString(value) {
			return false
		}
	}
	for key, values := range row.Tags {
		if !utf8.ValidString(key) {
			return false
		}
		for _, value := range values {
			if !utf8.ValidString(value) {
				return false
			}
		}
	}
	for _, key := range row.Nulls {
		if !utf8.ValidString(key) {
			return false
		}
	}
	return true
}

func appendRow(dst []byte, row LoadRow, compact bool) ([]byte, error) {
	if !row.ValidText() {
		return dst, ErrInvalid
	}
	if len(row.Namespace)+len(row.ID)+len(row.Text) > maxFrame {
		return dst, ErrLimit
	}
	if compact {
		dst = appendField(dst, []byte(row.Namespace))
		dst = appendField(dst, []byte(row.ID))
		dst = appendField(dst, []byte(row.Text))
		dst = binary.LittleEndian.AppendUint64(dst, uint64(row.Time))
		if len(row.Tags)+len(row.Metrics)+len(row.Nulls)+len(row.Fields)+len(row.Numbers)+len(row.Vectors)+len(row.Blobs) == 0 {
			return appendField(dst, nil), nil
		}
		row.Namespace, row.ID, row.Text, row.Time = "", "", "", 0
	}
	var request any = row
	if len(row.Blobs) > 0 {
		fields := row.Blobs
		row.Blobs = nil
		request = Frame{Metadata: row, Limit: maxFrame, Rows: []BlobRow{{Index: 0, Fields: fields}}}
	}
	data, err := MarshalRequest(request)
	if err == ErrLimit {
		return dst, err
	}
	if err != nil {
		return dst, ErrInvalid
	}
	defer clear(data)
	if len(data) > maxFrame {
		return dst, ErrLimit
	}
	if compact {
		return appendField(dst, data), nil
	}
	return append(dst, data...), nil
}

func OpenChunked(ctx context.Context, weights map[string]any, count int, at func(int) LoadRow, compact bool) (*Resident, LoadStats, error) {
	var out struct {
		ID uint64
		LoadStats
	}
	req := struct {
		operation
		Weights *map[string]any `json:"weights,omitempty"`
		Count   int             `json:"count"`
		Binary  bool            `json:"binary"`
	}{operation{"ranked", "load", 0}, nil, count, compact}
	if weights != nil {
		req.Weights = &weights
	}
	var timing Timing
	var seq uint32
	next := 0
	h := &host{sensitive: true, timing: &timing}
	h.Get = func(key string) ([]byte, error) {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		if key == "publish" && next == count {
			return []byte("commit"), nil
		}
		if key != strconv.FormatUint(uint64(seq), 10) || next >= count {
			return nil, ErrInvalid
		}
		start := time.Now()
		defer func() { timing.MarshalNS += time.Since(start).Nanoseconds() }()
		frame := make([]byte, 12, 4096)
		binary.LittleEndian.PutUint32(frame[4:], seq)
		if compact {
			copy(frame, "IRB1")
		} else {
			copy(frame, "IRJ1")
			frame = append(frame, '[')
		}
		framed := !compact && next < count && len(at(next).Blobs) > 0
		if framed {
			copy(frame, "IRS1")
			frame = frame[:12]
		}
		first := next
		for next < count && len(frame) < 1<<20 {
			if err := ctx.Err(); err != nil {
				clear(frame)
				return nil, err
			}
			before := len(frame)
			row := at(next)
			if !compact && !framed && len(row.Blobs) > 0 {
				break
			}
			if !compact && !framed && next != first {
				frame = append(frame, ',')
			}
			var err error
			if framed {
				frame = append(frame, 0, 0, 0, 0)
			}
			frame, err = appendRow(frame, row, compact)
			if framed && err == nil {
				binary.LittleEndian.PutUint32(frame[before:], uint32(len(frame)-before-4))
			}
			if err != nil {
				clear(frame)
				return nil, err
			}
			if len(frame) > maxFrame-1 {
				clear(frame[before:])
				if next == first {
					clear(frame)
					return nil, ErrLimit
				}
				frame = frame[:before]
				break
			}
			next++
		}
		if !compact && !framed {
			frame = append(frame, ']')
		}
		binary.LittleEndian.PutUint32(frame[8:], uint32(len(frame)-12))
		seq++
		return frame, nil
	}
	err := call(req, h, &out)
	if ctx.Err() != nil {
		err = ctx.Err()
	}
	if err != nil {
		if out.ID != 0 {
			(&Resident{id: out.ID}).Close()
		}
		return nil, LoadStats{}, err
	}
	if out.ID == 0 {
		return nil, LoadStats{}, ErrInvalid
	}
	out.Timing = timing
	return &Resident{id: out.ID}, out.LoadStats, nil
}
