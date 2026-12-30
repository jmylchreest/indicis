package native

import (
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
)

var ErrBusy = errors.New("indicis: storage lease unavailable")
var ErrAmbiguous = errors.New("indicis: uncertain publication, close and reopen")

// DatabaseCall shares the synchronous exchange and its cancellation lifetime.
func DatabaseCall(ctx context.Context, request, out any) (int, error) {
	return DatabaseCallUntil(ctx.Err, request, out, nil)
}

func DatabaseCallUntil(check func() error, request, out any, progress func([]byte) bool) (int, error) {
	return DatabaseCallTimedUntil(check, request, out, progress, nil)
}

// DatabaseCallTimedUntil reuses the synchronous call clock only when timing is requested.
func DatabaseCallTimedUntil(check func() error, request, out any, progress func([]byte) bool, timing *Timing) (int, error) {
	if err := check(); err != nil {
		return 0, err
	}
	var n int
	var cancelled error
	h := &host{timing: timing, Emit: progress, sensitive: true, requestBytes: &n, Allow: func([]byte) bool { cancelled = check(); return cancelled != nil }}
	err := call(request, h, out)
	if cancelled != nil {
		return n, cancelled
	}
	return n, err
}

type DatabaseID uint64

func (id *DatabaseID) UnmarshalJSON(p []byte) error {
	if len(p) > 0 && p[0] == '{' {
		var reply struct{ Failure string }
		if err := json.Unmarshal(p, &reply); err != nil {
			return err
		}
		if reply.Failure == "busy" {
			return ErrBusy
		}
		if reply.Failure == "ambiguous" {
			return ErrAmbiguous
		}
		return ErrInvalid
	}
	return json.Unmarshal(p, (*uint64)(id))
}

func DropDatabase(id DatabaseID) {
	_ = call(map[string]any{"op": "drop", "id": id}, nil, nil)
}

type PagedDiagnostics struct {
	EncodedBytes   uint64 `json:"encoded_bytes"`
	PrimaryReads   uint64 `json:"primary_reads"`
	GroupedBlocks  uint64 `json:"grouped_blocks"`
	UnmatchedBytes uint64 `json:"unmatched_bytes"`
	LocatorBytes   uint64 `json:"locator_bytes"`

	DirectoryReads                                      uint64 `json:"directory_reads"`
	DirectoryHits                                       uint64 `json:"directory_hits"`
	RowsExamined                                        uint64 `json:"rows_examined"`
	Secondary, Covering                                 bool
	BlocksSkipped                                       uint64 `json:"blocks_skipped"`
	PostingHits                                         uint64 `json:"posting_hits"`
	PostingReads                                        uint64 `json:"posting_reads"`
	Fallback                                            string
	Published, Used, Unrestricted, Rejected, Candidates uint64
	BlocksVisited                                       uint64 `json:"blocks_visited"`
	Hits, Misses, Decoded                               uint64
	AuxiliaryBytes                                      uint64 `json:"auxiliary_bytes"`
	PrimaryBytes                                        uint64 `json:"primary_bytes"`
}

// ProjectionCounters reads the versioned diagnostic prefix and borrows the
// remaining IBYT1 frame until the synchronous response decoder returns.
func ProjectionCounters(data []byte) (PagedDiagnostics, []byte, error) {
	var d PagedDiagnostics
	fields := []*uint64{&d.DirectoryReads, &d.DirectoryHits, &d.RowsExamined, &d.Hits, &d.Misses, &d.Decoded, &d.PrimaryBytes, &d.AuxiliaryBytes}
	if len(data) < 5 {
		return PagedDiagnostics{}, nil, ErrInvalid
	}
	switch string(data[:5]) {
	case "IBYD1":
	case "IBYD2":
		fields = append(fields, &d.EncodedBytes, &d.PrimaryReads, &d.GroupedBlocks, &d.UnmatchedBytes, &d.LocatorBytes)
	default:
		return PagedDiagnostics{}, nil, ErrInvalid
	}
	if len(data) < 5+len(fields)*8 {
		return PagedDiagnostics{}, nil, ErrInvalid
	}
	data = data[5:]
	for _, field := range fields {
		*field = binary.LittleEndian.Uint64(data)
		data = data[8:]
	}
	d.BlocksVisited = d.Hits + d.Misses
	if d.BlocksVisited < d.Hits {
		return PagedDiagnostics{}, nil, ErrInvalid
	}
	return d, data, nil
}
