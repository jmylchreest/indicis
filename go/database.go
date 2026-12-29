package indicis

import (
	"context"
	"runtime"
	"sync"
	"sync/atomic"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// ErrBusy indicates that the storage lease could not be acquired.
var ErrBusy = native.ErrBusy

// ErrAmbiguous requires closing and reopening the database to inspect its generation.
var ErrAmbiguous = native.ErrAmbiguous

// Changes applies complete upserts in order followed by deletions.
type Changes struct {
	Records []Record `json:"records,omitempty"`
	Delete  []Key    `json:"delete,omitempty"`
}

func (r Record) validText() bool { return native.LoadRow(r).ValidText() }
func (c Changes) validText() bool {
	for _, r := range c.Records {
		if !r.validText() {
			return false
		}
	}
	for _, k := range c.Delete {
		if !k.validText() {
			return false
		}
	}
	return true
}

// DatabaseStats reports the snapshot and the last publication or refresh.
// Revision belongs to the host. RequestBytes counts the last write or open request.
type DatabaseStats struct {
	Generation, Revision       uint64
	ChunksReused, RequestBytes int
}

// Database owns a durable store or a rebuildable host view. Copies share a lifetime.
type Database struct{ state *databaseState }
type databaseState struct {
	deferred   bool
	commits    chan func()
	mu         sync.RWMutex
	revoked    *atomic.Bool
	revokeOnce *sync.Once
	revokedCh  chan struct{}
	preparing  sync.WaitGroup
	writer     sync.Mutex
	id         native.DatabaseID
	bytes      int
}

type dbRequest struct {
	Options       *writerOptions    `json:"options,omitempty"`
	Enabled       *bool             `json:"enabled,omitempty"`
	Partition     *uint64           `json:"partition,omitempty"`
	Buckets       int               `json:"buckets,omitempty"`
	DeferResident bool              `json:"defer_resident,omitempty"`
	Cache         *uint64           `json:"cache,omitempty"`
	Workspace     *uint64           `json:"workspace,omitempty"`
	Pool          any               `json:"pool,omitempty"`
	Op            string            `json:"op"`
	Action        string            `json:"action"`
	ID            native.DatabaseID `json:"id,omitempty"`
	Path          string            `json:"path,omitempty"`
	Weights       map[string]any    `json:"weights,omitempty"`
	Records       []Record          `json:"records,omitempty"`
	Revision      uint64            `json:"revision"`
	Expected      uint64            `json:"expected"`
	Changes       any               `json:"changes,omitempty"`
	Query         *Query            `json:"query,omitempty"`
}

func newDatabaseState(id native.DatabaseID, revoked *atomic.Bool, revokeOnce *sync.Once, revokedCh chan struct{}) *databaseState {
	state := &databaseState{
		id:         id,
		revoked:    revoked,
		revokeOnce: revokeOnce,
		revokedCh:  revokedCh,
	}
	if id != 0 {
		runtime.SetFinalizer(state, (*databaseState).close)
	}
	return state
}

func (s *databaseState) close() {
	s.mu.Lock()
	id := s.id
	s.id = 0
	if s.commits != nil {
		close(s.commits)
		s.commits = nil
	}
	s.mu.Unlock()
	if id != 0 {
		runtime.SetFinalizer(s, nil)
	}
	s.preparing.Wait()
	if id != 0 {
		native.DropDatabase(id)
	}
}

func openIndex(ctx context.Context, req dbRequest) (*Database, error) {
	if o := req.Options; o != nil && o.Compression != CodecRaw && o.Compression != CodecGzip && o.Compression != CodecLZ4 {
		return nil, ErrInvalid
	}
	req.Op = "database_v1"
	if req.Action != "host" && (req.Path == "" || !utf8.ValidString(req.Path)) {
		return nil, ErrInvalid
	}
	var id native.DatabaseID
	n, err := native.DatabaseCall(ctx, req.frame(), &id)
	if err != nil {
		return nil, err
	}
	state := newDatabaseState(id, new(atomic.Bool), new(sync.Once), make(chan struct{}))
	state.bytes = n
	state.deferred = req.DeferResident
	return &Database{state}, nil
}

// CreateDatabase creates generation one in an existing private directory.
func (c NativeClient) CreateDatabase(ctx context.Context, path string) (*Database, error) {
	return openIndex(ctx, dbRequest{Action: "create", Path: path, Weights: c.Weights})
}

// OpenDatabase leases a trusted directory and reads the latest committed generation.
func OpenDatabase(ctx context.Context, path string) (*Database, error) {
	return openIndex(ctx, dbRequest{Action: "open", Path: path})
}

// runCommit is called under the exclusive state lock. Keep successive native
// allocations on one thread so an import does not grow a separate allocator
// arena per scheduler thread. The worker must not retain the database between
// calls, otherwise its finalizer cannot run.
func (s *databaseState) runCommit(call func()) {
	if s.commits == nil {
		s.commits = make(chan func())
		go commitLoop(s.commits)
	}
	done := make(chan any, 1)
	s.commits <- func() {
		defer func() { done <- recover() }()
		call()
	}
	if failure := <-done; failure != nil {
		panic(failure)
	}
}

func commitLoop(queue <-chan func()) {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	for call := range queue {
		call()
	}
}

// CreateWriter creates a database and requests deferred resident construction.
// The first durable write starts one OS-thread-bound worker until Close.
// Search, Pin or Refresh materialises the snapshot. Older libraries may build it eagerly.
func (c NativeClient) CreateWriter(ctx context.Context, path string) (*Database, error) {
	return openIndex(ctx, dbRequest{Action: "create", Path: path, Weights: c.Weights, DeferResident: true})
}

// OpenWriter opens a durable database with the same deferred behaviour as CreateWriter.
// Use a normal open when immediate validation of all records is required.
func OpenWriter(ctx context.Context, path string) (*Database, error) {
	return openIndex(ctx, dbRequest{Action: "open", Path: path, DeferResident: true})
}

// RankedCodec selects the representation of newly written ranked blocks.
type RankedCodec string

const (
	CodecRaw  RankedCodec = "raw"
	CodecLZ4  RankedCodec = "lz4"
	CodecGzip RankedCodec = "gzip"
)

type writerOptions struct {
	Compression RankedCodec `json:"compression"`
}

// CreateWriterWithCodec creates a deferred writer with an explicit write policy.
// A missing codec returns ErrUnavailable before creating the store.
func (c NativeClient) CreateWriterWithCodec(ctx context.Context, path string, codec RankedCodec) (*Database, error) {
	return openIndex(ctx, dbRequest{Action: "create_with_codec", Path: path, Weights: c.Weights, DeferResident: true, Options: &writerOptions{codec}})
}

// OpenWriterWithCodec overrides the next write policy for this handle. A successful
// commit records the preference. Older blocks still require their original codecs.
func OpenWriterWithCodec(ctx context.Context, path string, codec RankedCodec) (*Database, error) {
	return openIndex(ctx, dbRequest{Action: "open_with_codec", Path: path, DeferResident: true, Options: &writerOptions{codec}})
}

// OpenHost builds a disposable view of pre-authorised records at a source revision.
func (c NativeClient) OpenHost(ctx context.Context, revision uint64, rows []Record) (*Database, error) {
	if !(Changes{Records: rows}).validText() {
		return nil, ErrInvalid
	}
	return openIndex(ctx, dbRequest{Action: "host", Revision: revision, Records: rows, Weights: c.Weights})
}

// Close waits for outstanding operations and releases the lease. Repeated calls are safe.
func (d *Database) Close() {
	if d == nil || d.state == nil {
		return
	}
	d.state.close()
}

func (d *Database) run(ctx context.Context, req dbRequest) (Result, DatabaseStats, error) {
	if d == nil || d.state == nil {
		return Result{}, DatabaseStats{}, ErrClosed
	}
	s := d.state
	read := req.Action == "stats" || req.Action == "read"
	if read {
		s.mu.RLock()
		defer s.mu.RUnlock()
	} else {
		s.mu.Lock()
		defer s.mu.Unlock()
	}
	if s.id == 0 {
		return Result{}, DatabaseStats{}, ErrClosed
	}
	req.Op = "database_v1"
	req.ID = s.id
	var reply struct {
		DatabaseStats
		Failure string
		Stats   DatabaseStats
		Result  Result
	}
	check := s.check(ctx)
	var n int
	var err error
	call := func() { n, err = native.DatabaseCallUntil(check, req.frame(), &reply, nil) }
	if s.deferred && (req.Action == "commit" || req.Action == "publish_postings" || req.Action == "publish_weighted_pages" || req.Action == "publish_postings_batch" || req.Action == "publish_directory" || req.Action == "split_partition" || req.Action == "merge_partition" || req.Action == "partition_summaries") {
		if err := check(); err != nil {
			return Result{}, DatabaseStats{}, err
		}
		s.runCommit(call)
	} else {
		call()
	}
	if reply.Failure == "ambiguous" {
		err = ErrAmbiguous
	}
	if read && check() != nil {
		err = check()
	}
	if err != nil {
		return Result{}, DatabaseStats{}, err
	}
	if req.Changes != nil {
		s.bytes = n
	}
	if req.Query != nil {
		reply.DatabaseStats = reply.Stats
	}
	reply.RequestBytes = s.bytes
	return reply.Result, reply.DatabaseStats, nil
}

// Search returns results and metadata for the same snapshot.
func (d *Database) Search(ctx context.Context, q Query) (Result, DatabaseStats, error) {
	q = q.wire()
	return d.run(ctx, dbRequest{Action: "read", Query: &q})
}

// Stats reports the current generation and last write metrics.
func (d *Database) Stats(ctx context.Context) (DatabaseStats, error) {
	_, s, err := d.run(ctx, dbRequest{Action: "stats"})
	return s, err
}

// Commit atomically applies a durable batch against the expected generation.
// Cancellation after native admission cannot abort publication.
func (d *Database) Commit(ctx context.Context, expected uint64, changes Changes) (DatabaseStats, error) {
	if !changes.validText() {
		return DatabaseStats{}, ErrInvalid
	}
	return d.commit(ctx, expected, &changes)
}

func (d *Database) commit(ctx context.Context, expected uint64, changes any) (DatabaseStats, error) {
	if d != nil && d.state != nil {
		d.state.writer.Lock()
		defer d.state.writer.Unlock()
	}
	_, s, err := d.run(ctx, dbRequest{Action: "commit", Expected: expected, Changes: changes})
	return s, err
}

// PublishDirectory publishes directory pages while preserving the current routing map.
func (d *Database) PublishDirectory(ctx context.Context, expected uint64) (DatabaseStats, error) {
	if d != nil && d.state != nil {
		d.state.writer.Lock()
		defer d.state.writer.Unlock()
	}
	_, s, err := d.run(ctx, dbRequest{Action: "publish_directory", Expected: expected})
	return s, err
}

// PublishPostings incrementally builds disk-backed primary or weighted posting segments
// (including trigram keys) for any unindexed or mutated buckets in the current
// generation, reusing unchanged posting segments verbatim.
func (d *Database) PublishPostings(ctx context.Context, expected uint64) (DatabaseStats, error) {
	if d != nil && d.state != nil {
		d.state.writer.Lock()
		defer d.state.writer.Unlock()
	}
	_, s, err := d.run(ctx, dbRequest{Action: "publish_postings", Expected: expected})
	return s, err
}

// PublishPostingsBatch publishes up to buckets missing or outdated segments,
// returning the unchanged generation when complete. Call between write bursts
// with the last confirmed generation. Unpublished buckets remain searchable.
// This requires native support. Older libraries reject the action rather
// than silently performing an unbounded publication.
func (d *Database) PublishPostingsBatch(ctx context.Context, expected uint64, buckets int) (DatabaseStats, error) {
	return d.publishBatch(ctx, expected, buckets, "publish_postings_batch")
}

// PublishWeightedPages opts into IMFP3 for weighted databases. Upgrade all
// readers first. Repeat until the returned generation no longer advances.
func (d *Database) PublishWeightedPages(ctx context.Context, expected uint64, buckets int) (DatabaseStats, error) {
	return d.publishBatch(ctx, expected, buckets, "publish_weighted_pages")
}

func (d *Database) publishBatch(ctx context.Context, expected uint64, buckets int, action string) (DatabaseStats, error) {
	if buckets < 1 {
		return DatabaseStats{}, ErrInvalid
	}
	if d != nil && d.state != nil {
		d.state.writer.Lock()
		defer d.state.writer.Unlock()
	}
	_, s, err := d.run(ctx, dbRequest{Action: action, Expected: expected, Buckets: buckets})
	return s, err
}

// Refresh reloads the durable view and reports reused chunks. Commit refreshes automatically.
func (d *Database) Refresh(ctx context.Context) (DatabaseStats, error) {
	_, s, err := d.run(ctx, dbRequest{Action: "refresh"})
	return s, err
}

// Publish advances a host revision. Repeating the last identical transition is safe.
func (d *Database) Publish(ctx context.Context, expected, revision uint64, changes Changes) (DatabaseStats, error) {
	if !changes.validText() {
		return DatabaseStats{}, ErrInvalid
	}
	_, s, err := d.run(ctx, dbRequest{Action: "publish", Expected: expected, Revision: revision, Changes: &changes})
	return s, err
}

// ConfigureHost sets the derived index budget for a view created by OpenHost.
// Publish reuses unchanged chunks and scans chunks without acceleration.
// A nil Shared preserves an attached pool. Use empty options to drop acceleration.
// Primary records and query workspace are outside these limits.
func (d *Database) ConfigureHost(ctx context.Context, options ResidentOptions) (ResidentMemory, error) {
	return d.hostMemory(ctx, &options)
}

// HostMemory reports retained charges for the current OpenHost view.
func (d *Database) HostMemory(ctx context.Context) (ResidentMemory, error) {
	return d.hostMemory(ctx, nil)
}

func (d *Database) hostMemory(ctx context.Context, options *ResidentOptions) (ResidentMemory, error) {
	var out ResidentMemory
	if d == nil || d.state == nil {
		return out, ErrClosed
	}
	s := d.state
	req := struct {
		Op      string            `json:"op"`
		Action  string            `json:"action"`
		ID      native.DatabaseID `json:"id"`
		Options *ResidentOptions  `json:"options,omitempty"`
		Pool    any               `json:"pool,omitempty"`
	}{Op: "database_v1", Action: "host_memory", Options: options}
	if options != nil {
		pool, err := options.Shared.Descriptor()
		if err != nil {
			return out, err
		}
		req.Pool = pool
		req.Action = "configure_host"
		s.mu.Lock()
		defer s.mu.Unlock()
	} else {
		s.mu.RLock()
		defer s.mu.RUnlock()
	}
	if s.id == 0 {
		return out, ErrClosed
	}
	req.ID = s.id
	check := s.check(ctx)
	if err := check(); err != nil {
		return out, err
	}
	_, err := native.DatabaseCallUntil(check, req, &out, nil)
	if options == nil && check() != nil {
		return ResidentMemory{}, check()
	}
	if err != nil {
		return ResidentMemory{}, err
	}
	return out, nil
}
