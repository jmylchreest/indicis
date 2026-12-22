package native

import (
	"context"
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
	if err := check(); err != nil {
		return 0, err
	}
	var n int
	var cancelled error
	h := &host{Emit: progress, sensitive: true, requestBytes: &n, Allow: func([]byte) bool { cancelled = check(); return cancelled != nil }}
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
