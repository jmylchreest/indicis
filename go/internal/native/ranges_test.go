package native

import (
	"context"
	"errors"
	"testing"
)

func TestRangeStatus(t *testing.T) {
	ctx := context.Background()
	for status, want := range map[string]error{"busy": ErrBusy, "stale": ErrStale, "expired": ErrExpiredCursor, "conflict": ErrSnapshotConflict, "unknown": ErrInvalid, "": nil} {
		if got := (rangeReply{Generation: 4, Failure: status}).validate(ctx, 3, 0); !errors.Is(got, want) {
			t.Fatal(status, got)
		}
	}
	for _, r := range []rangeReply{{}, {Generation: 3}, {Generation: 4, Digests: []string{"bad"}}} {
		if !errors.Is(r.validate(ctx, 3, len(r.Digests)), ErrInvalid) {
			t.Fatal(r)
		}
	}
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	if _, _, err := ApplyRanges(cancelled, "recover_ranges", "", 0, Frame{}, nil, 0, 0); !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
}
