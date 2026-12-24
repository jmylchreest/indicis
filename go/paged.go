package indicis

import (
	"context"
	"github.com/jmylchreest/indicis/go/internal/native"
)

// PageOptions controls decoded page retention and estimated query workspace in bytes.
type PageOptions struct {
	Cache     uint64        // Zero streams without retention.
	Workspace uint64        // Allowance for frequency keys and ranked candidates.
	Shared    *MemoryBudget // Optional aggregate retention ceiling.
}

// PageStats reports retained bytes, cumulative decoded bytes and page counters.
type PageStats struct{ Used, Hits, Misses, Decoded, Evictions, Bypasses uint64 }

// PagedReader holds an exclusive lease on a committed generation. Close when done.
type PagedReader struct {
	db   *Database
	gate chan struct{}
}

// OpenPagedDatabase opens a pre-authorised database without building a resident view.
func OpenPagedDatabase(ctx context.Context, path string, options PageOptions) (*PagedReader, error) {
	pool, err := options.Shared.Descriptor()
	if err != nil {
		return nil, err
	}
	d, err := openIndex(ctx, dbRequest{Action: "open_paged", Path: path, Cache: &options.Cache, Workspace: &options.Workspace, Pool: pool})
	if err != nil {
		return nil, err
	}
	return &PagedReader{db: d, gate: make(chan struct{}, 1)}, nil
}

func (p *PagedReader) database() *Database {
	if p == nil {
		return nil
	}
	return p.db
}

// acquire serialises calls on the Go side so cancelled or revoked waiters never
// block inside the native runtime or delay Close. Lock order: gate -> s.mu.
func (p *PagedReader) acquire(ctx context.Context) (*databaseState, error) {
	d := p.database()
	if d == nil || d.state == nil || p.gate == nil {
		return nil, ErrClosed
	}
	s := d.state
	if err := s.check(ctx)(); err != nil {
		return nil, err
	}
	select {
	case p.gate <- struct{}{}:
	case <-s.revokedCh:
		return nil, ErrRevoked
	case <-ctx.Done():
		if s.revoked.Load() {
			return nil, ErrRevoked
		}
		return nil, ctx.Err()
	}
	if err := s.check(ctx)(); err != nil {
		<-p.gate
		return nil, err
	}
	return s, nil
}

// Close releases retained pages and the storage lease.
func (p *PagedReader) Close() { p.database().Close() }

// Revoke denies further reads. Call Close to release resources.
func (p *PagedReader) Revoke() { p.database().Revoke() }

// Search executes an exact direct plan. Unsupported plans never fall back to resident loading.
func (p *PagedReader) Search(ctx context.Context, q Query) (Result, DatabaseStats, error) {
	if _, err := p.acquire(ctx); err != nil {
		return Result{}, DatabaseStats{}, err
	}
	defer func() { <-p.gate }()
	return p.db.Search(ctx, q)
}

// Generation returns the committed generation currently pinned by this reader.
func (p *PagedReader) Generation(ctx context.Context) (uint64, error) {
	s, err := p.action(ctx, "stats")
	return s.Generation, err
}

// Refresh advances to the latest committed generation while reusing unchanged
// content-addressed directory and primary pages. Leaves the current snapshot
// intact if the newer root is missing or invalid.
func (p *PagedReader) Refresh(ctx context.Context) (uint64, error) {
	s, err := p.action(ctx, "refresh")
	return s.Generation, err
}

func (p *PagedReader) action(ctx context.Context, action string) (DatabaseStats, error) {
	s, err := p.acquire(ctx)
	if err != nil {
		return DatabaseStats{}, err
	}
	defer func() { <-p.gate }()
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.id == 0 {
		return DatabaseStats{}, ErrClosed
	}
	check := s.check(ctx)
	if err := check(); err != nil {
		return DatabaseStats{}, err
	}
	req := struct {
		Op     string            `json:"op"`
		Action string            `json:"action"`
		ID     native.DatabaseID `json:"id"`
	}{"database_v1", action, s.id}
	var out DatabaseStats
	_, err = native.DatabaseCallUntil(check, req, &out, nil)
	if stopped := check(); stopped != nil {
		return DatabaseStats{}, stopped
	}
	return out, err
}

// CacheStats reports retained primary pages and cumulative activity.
func (p *PagedReader) CacheStats(ctx context.Context) (PageStats, error) { return p.cache(ctx, false) }

// TrimCache releases retained primary pages and preserves activity counters.
func (p *PagedReader) TrimCache(ctx context.Context) (PageStats, error) { return p.cache(ctx, true) }

func (p *PagedReader) cache(ctx context.Context, trim bool) (PageStats, error) {
	s, err := p.acquire(ctx)
	if err != nil {
		return PageStats{}, err
	}
	defer func() { <-p.gate }()
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.id == 0 {
		return PageStats{}, ErrClosed
	}
	check := s.check(ctx)
	if err := check(); err != nil {
		return PageStats{}, err
	}
	req := struct {
		Op     string            `json:"op"`
		Action string            `json:"action"`
		ID     native.DatabaseID `json:"id"`
		Trim   bool              `json:"trim"`
	}{"database_v1", "page_cache", s.id, trim}
	var out PageStats
	_, err = native.DatabaseCallUntil(check, req, &out, nil)
	if !trim {
		if stopped := check(); stopped != nil {
			return PageStats{}, stopped
		}
	}
	return out, err
}
