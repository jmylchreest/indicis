package indicis

import (
	"context"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// Engine identifies a compiled resident retrieval strategy.
type Engine = native.Engine

const (
	Scan     = native.Scan
	Trigram  = native.Trigram
	Terms    = native.Terms
	Equality = native.Equality
)

// Capability describes one compiled strategy and its index schema.
type Capability = native.Capability

// OffloadOptions configures opt-in private ephemeral disk offload for derived chunks.
type OffloadOptions = native.OffloadOptions

// ResidentOptions controls optional postings and policy analysis. Budget is
// the maximum derived data charge in bytes. Zero disables derived data.
type ResidentOptions = native.ResidentOptions

// Selection defaults to automatic planning. Union combines candidate sets
// before verification. Explicit unavailable engines return ErrUnavailable.
type Selection = native.Selection

// Diagnostics contains only counts, plan metadata and durations in nanoseconds.
type Diagnostics = native.Diagnostics

// AllResidentEngines returns every optional resident accelerator identifier.
func AllResidentEngines() []Engine {
	return []Engine{Trigram, Equality, Terms}
}

// AllResidentOptions returns a ResidentOptions enabling every optional resident
// accelerator and prepared token caching within the supplied byte budget.
func AllResidentOptions(budget uint64) ResidentOptions {
	return ResidentOptions{
		Engines: AllResidentEngines(),
		Prepare: true,
		Budget:  budget,
	}
}

// Capabilities lists the engines available in the embedded Rust module.
func Capabilities() ([]Capability, error) { return native.Capabilities() }

// Configure atomically replaces this collection's configuration. Active queries
// finish on their original snapshot. Cancellation before publication aborts the build.
// A successful publication wins a simultaneous cancellation.
func (r *Resident) Configure(ctx context.Context, options ResidentOptions) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	if r == nil || r.state == nil {
		return ErrClosed
	}
	return r.state.Configure(ctx, options)
}

// SearchWith executes one query with an optional plan override and diagnostics.
func (r *Resident) SearchWith(ctx context.Context, q Query, s Selection, diagnostics bool) (Result, *Diagnostics, error) {
	if err := ctx.Err(); err != nil {
		return Result{}, nil, err
	}
	if r == nil || r.state == nil {
		return Result{}, nil, ErrClosed
	}
	result, stats, err := native.SearchWith[Query, Result](ctx, r.state, q.wire(), s, diagnostics)
	if ctx.Err() != nil {
		return Result{}, nil, ctx.Err()
	}
	return result, stats, err
}

// LoadStats includes transferred frame bytes and phase durations in nanoseconds.
type LoadStats = native.LoadStats

// Transport selects the chunk encoding for OpenChunked.
type Transport uint8

const (
	ChunkedJSON Transport = iota
	// BinaryV1 packs primary fields and retains JSON for sparse attributes.
	BinaryV1
)

// OpenChunked stages bounded frames and publishes only a complete snapshot.
// Close the returned resident when its authorisation or data changes.
func (c NativeClient) OpenChunked(ctx context.Context, rows []Record, format Transport) (*Resident, LoadStats, error) {
	if err := ctx.Err(); err != nil {
		return nil, LoadStats{}, err
	}
	if format > BinaryV1 {
		return nil, LoadStats{}, ErrInvalid
	}
	state, stats, err := native.OpenChunked(ctx, c.Weights, len(rows), func(i int) native.LoadRow { return native.LoadRow(rows[i]) }, format == BinaryV1)
	if err != nil {
		return nil, LoadStats{}, err
	}
	return &Resident{state: state}, stats, nil
}

// Explain selects a plan without scoring records. Pass the returned generation
// in Selection to reject a stale view with ErrStaleGeneration.
func (r *Resident) Explain(ctx context.Context, q Query, s Selection) (Diagnostics, error) {
	if err := ctx.Err(); err != nil {
		return Diagnostics{}, err
	}
	if r == nil || r.state == nil {
		return Diagnostics{}, ErrClosed
	}
	return native.Explain(r.state, q.wire(), s)
}

// OpenStream stages pre-authorised records in private scratch space until next
// returns io.EOF. The completed snapshot lives in memory. Close when finished.
func (c NativeClient) OpenStream(ctx context.Context, scratch string, next func() (Record, error)) (*Resident, LoadStats, error) {
	if next == nil {
		return nil, LoadStats{}, ErrInvalid
	}
	state, stats, _, err := native.Stream(ctx, c.Weights, "", scratch, 0, func() (native.LoadRow, error) { r, e := next(); return native.LoadRow(r), e })
	if err != nil {
		return nil, LoadStats{}, err
	}
	return &Resident{state: state}, stats, nil
}

// ImportStream publishes generation one in a fresh private directory using v4
// routing. Supply a private scratch directory. End the input with io.EOF.
// Upgrade readers first. Reopen after uncertain publication.
func (c NativeClient) ImportStream(ctx context.Context, path, scratch string, next func() (Record, error)) (uint64, error) {
	if path == "" || next == nil {
		return 0, ErrInvalid
	}
	_, _, generation, err := native.Stream(ctx, c.Weights, path, scratch, 0, func() (native.LoadRow, error) { r, e := next(); return native.LoadRow(r), e })
	return generation, err
}

// ImportStreamWithLeafRows sets the initial v4 leaf target (1 to 4096).
// Smaller leaves reduce scattered rewrite costs at the expense of more
// routing pages. Subsequent commits can grow leaves. Requires a matching
// native library. See ImportStream for staging and recovery requirements.
func (c NativeClient) ImportStreamWithLeafRows(ctx context.Context, path, scratch string, leafRows int, next func() (Record, error)) (uint64, error) {
	if path == "" || next == nil || leafRows < 1 || leafRows > 4096 {
		return 0, ErrInvalid
	}
	_, _, generation, err := native.Stream(ctx, c.Weights, path, scratch, leafRows, func() (native.LoadRow, error) { r, e := next(); return native.LoadRow(r), e })
	return generation, err
}

// BuildCapabilities reports modules compiled into the loaded native library.
func BuildCapabilities() ([]string, error) { return native.BuildCapabilities() }
