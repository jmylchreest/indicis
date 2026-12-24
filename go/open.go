package indicis

import (
	"context"
	"sync"
	"sync/atomic"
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
	Residency Residency
	Engines   []Engine
	Prepare   bool
	Budget    uint64
	Workspace uint64
	Shared    *MemoryBudget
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
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if path == "" || !utf8.ValidString(path) {
		return nil, ErrInvalid
	}
	residency := opts.Residency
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
		Op        string    `json:"op"`
		Action    string    `json:"action"`
		Path      string    `json:"path"`
		Residency Residency `json:"residency"`
		Engines   []Engine  `json:"engines,omitempty"`
		Prepare   bool      `json:"prepare,omitempty"`
		Budget    uint64    `json:"budget"`
		Workspace uint64    `json:"workspace"`
		Pool      any       `json:"pool,omitempty"`
	}{
		Op:        "database_v1",
		Action:    "open_unified",
		Path:      path,
		Residency: residency,
		Engines:   opts.Engines,
		Prepare:   opts.Prepare,
		Budget:    opts.Budget,
		Workspace: workspace,
		Pool:      pool,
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

func (c *CollectionReader) stats(ctx context.Context) (unifiedStats, error) {
	s, err := c.acquire(ctx)
	if err != nil {
		return unifiedStats{}, err
	}
	defer func() { <-c.gate }()
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.id == 0 {
		return unifiedStats{}, ErrClosed
	}
	check := s.check(ctx)
	if err := check(); err != nil {
		return unifiedStats{}, err
	}
	req := struct {
		Op     string            `json:"op"`
		Action string            `json:"action"`
		ID     native.DatabaseID `json:"id"`
	}{"database_v1", "stats", s.id}
	var out unifiedStats
	_, err = native.DatabaseCallUntil(check, req, &out, nil)
	if stopped := check(); stopped != nil {
		return unifiedStats{}, stopped
	}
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
	s, err := c.acquire(ctx)
	if err != nil {
		return 0, err
	}
	defer func() { <-c.gate }()
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.id == 0 {
		return 0, ErrClosed
	}
	check := s.check(ctx)
	if err := check(); err != nil {
		return 0, err
	}
	req := struct {
		Op     string            `json:"op"`
		Action string            `json:"action"`
		ID     native.DatabaseID `json:"id"`
	}{"database_v1", "refresh", s.id}
	var out DatabaseStats
	_, err = native.DatabaseCallUntil(check, req, &out, nil)
	if stopped := check(); stopped != nil {
		return 0, stopped
	}
	return out.Generation, err
}

// Trim releases cached pages where supported by the active strategy.
func (c *CollectionReader) Trim(ctx context.Context) error {
	s, err := c.acquire(ctx)
	if err != nil {
		return err
	}
	defer func() { <-c.gate }()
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
		Trim   bool              `json:"trim"`
	}{"database_v1", "page_cache", s.id, true}
	var out PageStats
	_, err = native.DatabaseCallUntil(check, req, &out, nil)
	return err
}
