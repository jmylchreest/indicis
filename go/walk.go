package indicis

import (
	"bytes"
	"context"
	"encoding/json"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// WalkRecords takes the exclusive file lease and visits live records at the
// expected head in storage order. Use only for fully authorised offline
// administration. This returns all fields, including non-projectable ones.
// Callbacks are synchronous. Do not reenter the store. Treat output as
// provisional until success, since later blocks may fail verification.
func WalkRecords(ctx context.Context, path string, expected uint64, visit func(Record) error) (uint64, error) {
	if path == "" || !utf8.ValidString(path) || expected == 0 || visit == nil {
		return 0, ErrInvalid
	}
	var reply struct {
		Generation, Count uint64
		Failure           string
	}
	req := struct {
		dbRequest
		Frames bool `json:"frames"`
	}{dbRequest{Action: "walk_records", Path: path, Expected: expected}, true}
	req.Op = "database_v1"
	var count uint64
	var stopped error
	_, err := native.DatabaseCallUntil(ctx.Err, req, &reply, func(data []byte) bool {
		for len(data) > 0 {
			if stopped = ctx.Err(); stopped != nil {
				return true
			}
			r, rest, ok := walkRecord(data)
			if !ok {
				stopped = ErrInvalid
				return true
			}
			if stopped = visit(r); stopped != nil {
				return true
			}
			count++
			data = rest
		}
		return false
	})
	if stopped != nil {
		return 0, stopped
	}
	if err != nil {
		return 0, err
	}
	if err = ctx.Err(); err != nil {
		return 0, err
	}
	switch reply.Failure {
	case "busy":
		return 0, ErrBusy
	case "stale":
		return 0, ErrStaleGeneration
	case "":
		if reply.Generation == expected && reply.Count == count {
			return count, nil
		}
	}
	return 0, ErrInvalid
}

// Consume the length-delimited prefix before looking for a newline in metadata.
func walkRecord(data []byte) (Record, []byte, bool) {
	var r Record
	var entries wireFrame
	if tail, ok := bytes.CutPrefix(data, []byte("IBLB0001")); ok {
		f := wireFrame(tail)
		entries = f.part()
		if len(entries) == 0 {
			return r, nil, false
		}
		data = f
	}
	row, rest, ok := bytes.Cut(data, []byte{'\n'})
	if !ok || json.Unmarshal(row, &r) != nil || r.ID == "" || r.Namespace == "" {
		return r, nil, false
	}
	if len(entries) > 0 {
		if len(r.Blobs) > 0 {
			return r, nil, false
		}
		r.Blobs = make(Blobs)
		prev := ""
		for len(entries) > 0 {
			i, ok := entries.size()
			name := entries.part()
			v := entries.part()
			if !ok || i != 0 || v == nil || !utf8.Valid(name) || string(name) <= prev {
				return r, nil, false
			}
			prev = string(name)
			r.Blobs[prev] = bytes.Clone(v)
		}
		if _, err := r.Blobs.Size(); err != nil {
			return r, nil, false
		}
	}
	return r, rest, true
}
