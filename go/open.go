package indicis

import (
	"context"
	"encoding/json"
	"sync"
	"sync/atomic"
	"time"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// Residency selects how a unified CollectionReader retains decoded data and indexes.
type Residency string

const (
	ResidencyLazy      Residency = "lazy"
	ResidencyBudgeted  Residency = "budgeted"
	ResidencyFull      Residency = "full"
	ResidencyAutomatic Residency = "automatic"
)

// OpenOptions configures the unified Open entry point across residency modes.
type OpenOptions struct {
	// PackTableBytes permits preloading a snapshot pack directory outside the decoded cache.
	PackTableBytes uint64
	// LocatorDirectory attaches trusted generation-bound key shards to a paged reader.
	LocatorDirectory string
	// ResidentDecodedBytes limits decoded blocks on full open and refresh.
	// Zero uses 512 MiB. This is independent of Budget and process RSS.
	// Requires a matching native library. Paged readers ignore this option.
	ResidentDecodedBytes uint64
	Residency            Residency
	Engines              []Engine
	Prepare              bool
	Budget               uint64
	Workspace            uint64
	Shared               *MemoryBudget
	ReadOnly             bool
}

// CollectionReader provides a uniform reader surface backed by Rust's
// CollectionReader across Lazy, Budgeted, Full and Automatic policies.
type CollectionReader struct {
	residency Residency
	db        *Database
	gate      chan struct{}
}

// Open opens a durable collection at path using the requested Residency policy.
// Call Close when done.
func Open(ctx context.Context, path string, opts OpenOptions) (*CollectionReader, error) {
	return openCollection(ctx, path, opts, 0)
}

// OpenSnapshot reads a fixed generation without listing or writing to path.
// The caller must authenticate the source and retain all objects until Close.
// Refresh stays on this generation. Use Open with ReadOnly for a live store.
// Requires a native library that supports the open_snapshot action.
func OpenSnapshot(ctx context.Context, path string, generation uint64, opts OpenOptions) (*CollectionReader, error) {
	if generation == 0 {
		return nil, ErrInvalid
	}
	return openCollection(ctx, path, opts, generation)
}

func openCollection(ctx context.Context, path string, opts OpenOptions, generation uint64) (*CollectionReader, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if path == "" || !utf8.ValidString(path) {
		return nil, ErrInvalid
	}
	if generation == 0 && opts.PackTableBytes != 0 || !utf8.ValidString(opts.LocatorDirectory) || opts.LocatorDirectory != "" && opts.Residency == ResidencyFull {
		return nil, ErrInvalid
	}
	residency := opts.Residency
	// Resolve locally so older libraries cannot silently choose full residency.
	if residency == ResidencyAutomatic {
		residency = ResidencyBudgeted
		if opts.Budget == 0 {
			residency = ResidencyLazy
		}
	}
	if residency == "" {
		residency = ResidencyBudgeted
	}
	workspace := opts.Workspace
	if workspace == 0 {
		workspace = 4 << 20
	}
	pool, err := opts.Shared.Descriptor()
	if err != nil {
		return nil, err
	}
	req := struct {
		TableBudget          uint64    `json:"table_budget,omitempty"`
		Generation           uint64    `json:"generation,omitempty"`
		Op                   string    `json:"op"`
		Action               string    `json:"action"`
		Path                 string    `json:"path"`
		Residency            Residency `json:"residency"`
		Engines              []Engine  `json:"engines,omitempty"`
		Prepare              bool      `json:"prepare,omitempty"`
		Budget               uint64    `json:"budget"`
		Workspace            uint64    `json:"workspace"`
		ResidentDecodedBytes uint64    `json:"resident_decoded_bytes,omitempty"`
		Pool                 any       `json:"pool,omitempty"`
		ReadOnly             bool      `json:"read_only,omitempty"`
	}{
		TableBudget:          opts.PackTableBytes,
		Op:                   "database_v1",
		Action:               "open_unified",
		Path:                 path,
		Residency:            residency,
		Engines:              opts.Engines,
		Prepare:              opts.Prepare,
		Budget:               opts.Budget,
		Workspace:            workspace,
		ResidentDecodedBytes: opts.ResidentDecodedBytes,
		Pool:                 pool,
		ReadOnly:             opts.ReadOnly,
	}
	if generation != 0 {
		req.Action = "open_snapshot"
		req.Generation = generation
		req.ReadOnly = true
	}
	// Older libraries must reject a custom allowance instead of ignoring it.
	if opts.ResidentDecodedBytes != 0 {
		req.Action += "_decoded"
	}
	var id native.DatabaseID
	n, err := native.DatabaseCall(ctx, req, &id)
	if err != nil {
		return nil, err
	}
	state := newDatabaseState(id, new(atomic.Bool), new(sync.Once), make(chan struct{}))
	state.bytes = n
	r := &CollectionReader{
		db:   &Database{state},
		gate: make(chan struct{}, 1),
	}
	stats, err := r.stats(ctx)
	if err != nil {
		r.Close()
		return nil, err
	}
	r.residency = stats.Residency
	if opts.LocatorDirectory != "" {
		if err := r.AttachShards(ctx, opts.LocatorDirectory, SecondaryFields{}); err != nil {
			r.Close()
			return nil, err
		}
	}
	return r, nil
}

type unifiedStats struct {
	Generation uint64    `json:"generation"`
	Residency  Residency `json:"residency"`
}

func (c *CollectionReader) acquire(ctx context.Context) (*databaseState, error) {
	if c == nil || c.db == nil || c.db.state == nil || c.gate == nil {
		return nil, ErrClosed
	}
	s := c.db.state
	if err := s.check(ctx)(); err != nil {
		return nil, err
	}
	select {
	case c.gate <- struct{}{}:
	case <-s.revokedCh:
		return nil, ErrRevoked
	case <-ctx.Done():
		if s.revoked.Load() {
			return nil, ErrRevoked
		}
		return nil, ctx.Err()
	}
	if err := s.check(ctx)(); err != nil {
		<-c.gate
		return nil, err
	}
	return s, nil
}

func (c *CollectionReader) call(ctx context.Context, action string, trim bool, out any) error {
	return c.callQuery(ctx, action, trim, nil, nil, out)
}

func (c *CollectionReader) callQuery(ctx context.Context, action string, trim bool, q *Query, lookup *lookupRequest, out any) error {
	return c.callQueryTimed(ctx, action, trim, q, lookup, out, nil)
}

func (c *CollectionReader) callQueryTimed(ctx context.Context, action string, trim bool, q *Query, lookup *lookupRequest, out any, d *ReaderDiagnostics) error {
	var start time.Time
	if d != nil {
		start = time.Now()
	}
	s, err := c.acquire(ctx)
	if err != nil {
		return err
	}
	defer func() { <-c.gate }()
	var timing *native.Timing
	if d != nil {
		d.GateNS = time.Since(start).Nanoseconds()
		timing = &d.Timing
	}
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.id == 0 {
		return ErrClosed
	}
	check := s.check(ctx)
	if err := check(); err != nil {
		return err
	}
	req := struct {
		Op     string            `json:"op"`
		Action string            `json:"action"`
		ID     native.DatabaseID `json:"id"`
		Trim   bool              `json:"trim,omitempty"`
		Query  *Query            `json:"query,omitempty"`
		*lookupRequest
	}{"database_v1", action, s.id, trim, q, lookup}
	_, err = native.DatabaseCallTimedUntil(check, req, out, nil, timing)
	if !trim {
		if stopped := check(); stopped != nil {
			return stopped
		}
	}
	return err
}

func (c *CollectionReader) stats(ctx context.Context) (unifiedStats, error) {
	var out unifiedStats
	err := c.call(ctx, "stats", false, &out)
	return out, err
}

// Residency returns the effective retention strategy selected by Rust.
func (c *CollectionReader) Residency() Residency {
	if c == nil {
		return ""
	}
	return c.residency
}

// Generation returns the committed generation currently pinned by this reader.
func (c *CollectionReader) Generation(ctx context.Context) (uint64, error) {
	s, err := c.stats(ctx)
	return s.Generation, err
}

// Close releases retained resources and the underlying storage lease.
func (c *CollectionReader) Close() {
	if c != nil && c.db != nil {
		c.db.Close()
	}
}

// Revoke denies further reads. Call Close to release resources.
func (c *CollectionReader) Revoke() {
	if c != nil && c.db != nil {
		c.db.Revoke()
	}
}

// Search executes a query against the pinned generation.
func (c *CollectionReader) Search(ctx context.Context, q Query) (Result, DatabaseStats, error) {
	if _, err := c.acquire(ctx); err != nil {
		return Result{}, DatabaseStats{}, err
	}
	defer func() { <-c.gate }()
	return c.db.Search(ctx, q)
}

// Refresh advances the collection to the latest committed generation, reusing
// unchanged pages or chunks where possible.
func (c *CollectionReader) Refresh(ctx context.Context) (uint64, error) {
	var out DatabaseStats
	err := c.call(ctx, "refresh", false, &out)
	return out.Generation, err
}

// Trim releases cached pages where supported by the active strategy.
func (c *CollectionReader) Trim(ctx context.Context) error {
	var out PageStats
	return c.call(ctx, "page_cache", true, &out)
}

// PagedDiagnostics reports query-local counters. Candidates precede access
// checks. Only expose this information to trusted operators.
type PagedDiagnostics native.PagedDiagnostics

// SearchDiagnostics reports the effective mode and one set of execution counters.
type SearchDiagnostics struct {
	Residency Residency
	Paged     *PagedDiagnostics
	Resident  *Diagnostics
}

// SearchWithDiagnostics returns results and counters from the same execution.
// Requires a native library with read_diagnostics support.
func (c *CollectionReader) SearchWithDiagnostics(ctx context.Context, q Query) (Result, SearchDiagnostics, error) {
	reply, err := c.searchReport(ctx, q, nil)
	return reply.Response.Result, reply.Diagnostics, err
}

// ReaderDiagnostics reports timings in nanoseconds and counters from a single
// successful operation. Only share them with trusted operators. GateNS covers
// acquisition of this reader. CallNS includes native work and CopyNS. MarshalNS
// and UnmarshalNS measure Go request encoding and response decoding separately.
type ReaderDiagnostics struct {
	Generation uint64
	GateNS     int64
	native.Timing
	SearchDiagnostics
}

// SearchWithTimings adds reader and transport timings to SearchWithDiagnostics.
// The generation and counters come from the same search, including empty results.
func (c *CollectionReader) SearchWithTimings(ctx context.Context, q Query) (Result, ReaderDiagnostics, error) {
	var d ReaderDiagnostics
	reply, err := c.searchReport(ctx, q, &d)
	if err != nil {
		return Result{}, ReaderDiagnostics{}, err
	}
	d.Generation = reply.Response.Generation
	d.SearchDiagnostics = reply.Diagnostics
	return reply.Response.Result, d, nil
}

type searchReport struct {
	Response struct {
		Result
		Generation uint64
	} `json:"result"`
	Diagnostics SearchDiagnostics
}

func (c *CollectionReader) searchReport(ctx context.Context, q Query, d *ReaderDiagnostics) (searchReport, error) {
	var reply searchReport
	q = q.wire()
	if err := c.callQueryTimed(ctx, "read_diagnostics", false, &q, nil, &reply, d); err != nil {
		return searchReport{}, err
	}
	if d != nil && reply.Response.Generation == 0 {
		return searchReport{}, ErrInvalid
	}
	return reply, nil
}

type lookupRequest struct {
	IOCounters bool         `json:"io_counters,omitempty"`
	Frames     bool         `json:"frames,omitempty"`
	Cover      *CoverFields `json:"cover,omitempty"`
	*CoverQuery
	Primary   uint64           `json:"primary"`
	Auxiliary uint64           `json:"auxiliary"`
	Path      string           `json:"path,omitempty"`
	Spec      *SecondaryFields `json:"spec,omitempty"`
	Digest    string           `json:"digest,omitempty"`
	Key       *Key             `json:"key,omitempty"`
	Keys      *[]Key           `json:"keys,omitempty"`
	Fields    []string         `json:"fields"`
}

// Lookup projects a key on this reader's pinned v4 binary generation.
// Use a pre-authorised collection.
// A nil map with a nil error means absent. An empty selection tests
// existence. The generation belongs to the same read as the values.
func (c *CollectionReader) Lookup(ctx context.Context, key Key, fields []string) (map[string]json.RawMessage, uint64, error) {
	if !utf8.ValidString(key.Namespace) || !utf8.ValidString(key.ID) {
		return nil, 0, ErrInvalid
	}
	for _, field := range fields {
		if !utf8.ValidString(field) {
			return nil, 0, ErrInvalid
		}
	}
	if fields == nil {
		fields = []string{}
	}
	var out struct {
		Generation uint64
		Values     map[string]json.RawMessage
	}
	if err := c.callQuery(ctx, "lookup", false, nil, &lookupRequest{Key: &key, Fields: fields}, &out); err != nil {
		return nil, 0, err
	}
	if out.Generation == 0 {
		return nil, 0, ErrInvalid
	}
	return out.Values, out.Generation, nil
}

// LookupMany projects keys in order on one generation. Missing keys return nil entries.
func (c *CollectionReader) LookupMany(ctx context.Context, keys []Key, fields []string) ([]map[string]json.RawMessage, uint64, error) {
	req, err := batchRequest(keys, fields)
	if err != nil {
		return nil, 0, err
	}
	var out struct {
		Generation uint64
		Values     []map[string]json.RawMessage
	}
	if err := c.callQuery(ctx, "lookup_many", false, nil, req, &out); err != nil {
		return nil, 0, err
	}
	if out.Generation == 0 || len(out.Values) != len(keys) {
		return nil, 0, ErrInvalid
	}
	return out.Values, out.Generation, nil
}

// LimitPages trims cached pages and applies independent byte ceilings below
// the open-time aggregate limit. Zero disables retention for that class.
func (c *CollectionReader) LimitPages(ctx context.Context, primary, auxiliary uint64) error {
	var ok bool
	if err := c.callQuery(ctx, "limit_pages", false, nil, &lookupRequest{Primary: primary, Auxiliary: auxiliary}, &ok); err != nil {
		return err
	}
	if !ok {
		return ErrInvalid
	}
	return nil
}

func batchRequest(keys []Key, fields []string) (*lookupRequest, error) {
	for _, key := range keys {
		if !utf8.ValidString(key.Namespace) || !utf8.ValidString(key.ID) {
			return nil, ErrInvalid
		}
	}
	for _, field := range fields {
		if !utf8.ValidString(field) {
			return nil, ErrInvalid
		}
	}
	if fields == nil {
		fields = []string{}
	}
	if keys == nil {
		keys = []Key{}
	}
	return &lookupRequest{Keys: &keys, Fields: fields}, nil
}
