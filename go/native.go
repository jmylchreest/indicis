package indicis

import (
	"context"
	"encoding/json"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// ErrInvalid indicates malformed input or index data.
var ErrInvalid = native.ErrInvalid

// ErrClosed indicates that a shared resource has been closed.
var ErrClosed = native.ErrClosed

// ErrUnavailable indicates a native runtime or data availability failure.
var ErrUnavailable = native.ErrUnavailable

// ErrLimit indicates an exceeded request or result budget.
var ErrLimit = native.ErrLimit

// NativeClient executes in-process batches.
type NativeClient struct{ Weights map[string]any }

// Search checks cancellation before and after the synchronous native call.
func (c NativeClient) Search(ctx context.Context, records []Record, queries ...Query) ([]Result, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	input, err := encodeBatch(c.Weights, records, queries, true)
	if err != nil {
		return nil, err
	}
	defer clear(input)
	return rankedResults(ctx, len(queries), input, native.Batch)
}

func rankedResults(ctx context.Context, n int, input []byte, run func([]byte) ([]byte, error)) ([]Result, error) {
	output, err := run(input)
	defer clear(output)
	if ctx.Err() != nil {
		return nil, ctx.Err()
	}
	if err != nil {
		return nil, err
	}
	return decode(output, n)
}

// Resident retains pre-authorised data in Rust until Close. All copies share a lifetime.
type Resident struct{ state *native.Resident }

// Open indexes the supplied records once. Call Close before changing access or data.
func (c NativeClient) Open(ctx context.Context, records []Record) (*Resident, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	input, err := encodeBatch(c.Weights, records, nil, true)
	if err != nil {
		return nil, err
	}
	defer clear(input)
	state, err := native.OpenResident(input)
	if err != nil {
		return nil, err
	}
	index := &Resident{state: state}
	if err := ctx.Err(); err != nil {
		index.Close()
		return nil, err
	}
	return index, nil
}

// Close waits for active calls and releases the snapshot. Repeated calls are safe.
func (r *Resident) Close() {
	if r == nil || r.state == nil {
		return
	}
	r.state.Close()
}

// Search runs queries against the immutable snapshot. Cancellation is checked
// at call boundaries. No records are serialised or reindexed during a search.
func (r *Resident) Search(ctx context.Context, queries ...Query) ([]Result, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if len(queries) > 128 {
		return nil, ErrLimit
	}
	if r == nil || r.state == nil {
		return nil, ErrClosed
	}
	if queries == nil {
		queries = []Query{}
	}
	input, err := json.Marshal(wireQueries(queries))
	if err != nil {
		return nil, ErrInvalid
	}
	defer clear(input)
	return rankedResults(ctx, len(queries), input, r.state.Search)
}
