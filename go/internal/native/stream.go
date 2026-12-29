package native

import (
	"context"
	"encoding/binary"
	"fmt"
	"io"
	"unicode/utf8"
)

// Stream pulls complete IRJ1 or length-delimited IRS1 frames. Empty path requests a resident handle.
func Stream(ctx context.Context, weights map[string]any, path, scratch string, leafRows int, next func() (LoadRow, error)) (*Resident, LoadStats, uint64, error) {
	if err := ctx.Err(); err != nil {
		return nil, LoadStats{}, 0, err
	}
	if scratch == "" || !utf8.ValidString(scratch) || !utf8.ValidString(path) {
		return nil, LoadStats{}, 0, ErrInvalid
	}
	action := "stream"
	if leafRows != 0 {
		action = "stream_ranges"
	}
	req := struct {
		operation
		Weights  map[string]any `json:"weights,omitempty"`
		Path     string         `json:"path,omitempty"`
		Scratch  string         `json:"scratch"`
		LeafRows int            `json:"leaf_rows,omitempty"`
	}{operation{"ranked", action, 0}, weights, path, scratch, leafRows}
	h := &host{ctx: ctx, sensitive: true}
	var seq uint32
	var pending []byte
	var hasBlobs bool
	defer func() { clear(pending) }()
	done := false
	h.Get = func(key string) ([]byte, error) {
		if key != fmt.Sprintf("%d/%d", seq/32, seq%32) {
			return nil, ErrInvalid
		}
		frame := make([]byte, 12, 4096)
		copy(frame, "IRJ1")
		binary.LittleEndian.PutUint32(frame[4:], seq)
		frame = append(frame, '[')
		framed := false
		for !done && len(frame) < 1<<20 {
			if err := ctx.Err(); err != nil {
				clear(frame)
				return nil, err
			}
			if pending == nil {
				row, err := next()
				if err == io.EOF {
					done = true
					break
				}
				if err != nil {
					clear(frame)
					return nil, err
				}
				hasBlobs = len(row.Blobs) > 0
				pending, err = appendRow(nil, row, false)
				if err != nil {
					clear(frame)
					return nil, err
				}
			}
			if len(frame) == 13 && hasBlobs {
				framed = true
				copy(frame, "IRS1")
				frame = frame[:12]
			}
			if hasBlobs && !framed {
				break
			}
			if len(pending) > maxFrame-14 || framed && len(pending) > maxFrame-16 {
				clear(frame)
				return nil, ErrLimit
			}
			if framed {
				if len(frame)+len(pending)+4 > maxFrame {
					break
				}
				frame = appendField(frame, pending)
			} else {
				if len(frame) > 13 {
					if len(frame)+len(pending)+2 > maxFrame {
						break
					}
					frame = append(frame, ',')
				}
				frame = append(frame, pending...)
			}
			clear(pending)
			pending = nil
		}
		if len(frame) == 13 {
			return []byte("commit"), nil
		}
		if !framed {
			frame = append(frame, ']')
		}
		binary.LittleEndian.PutUint32(frame[8:], uint32(len(frame)-12))
		seq++
		return frame, nil
	}
	if path != "" {
		var generation uint64
		err := call(req, h, &generation)
		return nil, LoadStats{}, generation, err
	}
	var out struct {
		ID uint64
		LoadStats
	}
	err := call(req, h, &out)
	if err == nil && out.ID == 0 {
		err = ErrInvalid
	}
	if err != nil {
		return nil, LoadStats{}, 0, err
	}
	return &Resident{id: out.ID}, out.LoadStats, 0, nil
}
