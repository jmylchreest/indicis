package native

import "context"

func databaseStatus(ctx context.Context, status string) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	switch status {
	case "":
		return nil
	case "busy":
		return ErrBusy
	case "conflict":
		return ErrSnapshotConflict
	case "expired":
		return ErrExpiredCursor
	case "stale":
		return ErrStale
	default:
		return ErrInvalid
	}
}

type rangeRequest struct {
	Destination string `json:"destination,omitempty"`
	Specs       any    `json:"specs,omitempty"`
	Op          string `json:"op"`
	Action      string `json:"action"`
	Path        string `json:"path"`
	Expected    uint64 `json:"expected"`
	Changes     any    `json:"changes"`
	Outputs     any    `json:"outputs,omitempty"`
	Rows        int    `json:"rows,omitempty"`
	Bytes       uint64 `json:"bytes,omitempty"`
	Batches     uint64 `json:"batches,omitempty"`
}
type rangeReply struct {
	Parts      int
	Generation uint64
	Digests    []string
	Failure    string
}

func (r rangeReply) validate(ctx context.Context, expected uint64, count int) error {
	if err := databaseStatus(ctx, r.Failure); err != nil {
		return err
	}
	if r.Generation == 0 || expected != 0 && r.Generation != expected+1 || len(r.Digests) != count {
		return ErrInvalid
	}
	for _, digest := range r.Digests {
		if len(digest) != 64 {
			return ErrInvalid
		}
	}
	return nil
}

func CommitSharded(ctx context.Context, path, directory string, expected uint64, changes Frame, specs any) (uint64, int, error) {
	req := rangeRequest{Op: "database_v1", Action: "commit_sharded", Path: path, Destination: directory, Expected: expected, Changes: changes.Metadata, Specs: specs}
	var reply rangeReply
	if _, err := DatabaseCall(ctx, Frame{Metadata: req, Rows: changes.Rows}, &reply); err != nil {
		return 0, 0, err
	}
	if err := reply.validate(ctx, expected, 0); err != nil {
		return 0, 0, err
	}
	if reply.Parts < 0 {
		return 0, 0, ErrInvalid
	}
	return reply.Generation, reply.Parts, nil
}

func ApplyRanges(ctx context.Context, action, path string, expected uint64, changes Frame, outputs any, count, rows int) (uint64, []string, error) {
	req := rangeRequest{Op: "database_v1", Action: action, Path: path, Expected: expected, Changes: changes.Metadata, Rows: rows}
	if action == "commit_indexed" {
		req.Outputs = outputs
	}
	var r rangeReply
	if _, err := DatabaseCall(ctx, Frame{Metadata: req, Rows: changes.Rows}, &r); err != nil {
		return 0, nil, err
	}
	if err := r.validate(ctx, expected, count); err != nil {
		return 0, nil, err
	}
	return r.Generation, r.Digests, nil
}

type WalReceipt struct{ Generation, Bytes, Batches uint64 }

func AppendRanges(ctx context.Context, path string, expected uint64, changes Frame, maxBytes, maxBatches uint64) (WalReceipt, error) {
	req := rangeRequest{Op: "database_v1", Action: "append_ranges", Path: path, Expected: expected, Changes: changes.Metadata, Bytes: maxBytes, Batches: maxBatches}
	var r struct {
		WalReceipt
		Failure string
	}
	if _, err := DatabaseCall(ctx, Frame{Metadata: req, Rows: changes.Rows}, &r); err != nil {
		return WalReceipt{}, err
	}
	if err := databaseStatus(ctx, r.Failure); err != nil {
		return WalReceipt{}, err
	}
	if r.Generation == 0 || r.Batches == 0 {
		return WalReceipt{}, ErrInvalid
	}
	return r.WalReceipt, nil
}

func Compact(ctx context.Context, path string, names []string, apply bool, maxPacks uint64, out any) error {
	req := struct {
		Op       string   `json:"op"`
		Action   string   `json:"action"`
		Path     string   `json:"path"`
		Names    []string `json:"names"`
		Apply    bool     `json:"apply"`
		MaxPacks uint64   `json:"max_packs,omitempty"`
	}{"database_v1", "compact_packs", path, names, apply, maxPacks}
	if maxPacks != 0 {
		req.Action = "compact_packs_step"
	}
	_, err := DatabaseCall(ctx, req, out)
	return err
}
