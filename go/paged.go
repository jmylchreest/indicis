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
type PagedReader struct{ db *Database }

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
	return &PagedReader{db: d}, nil
}

func (p *PagedReader) database() *Database {
	if p == nil {
		return nil
	}
	return p.db
}

// Close releases retained pages and the storage lease.
func (p *PagedReader) Close() { p.database().Close() }

// Revoke denies further reads. Call Close to release resources.
func (p *PagedReader) Revoke() { p.database().Revoke() }

// Search executes an exact direct plan. Unsupported plans never fall back to resident loading.
func (p *PagedReader) Search(ctx context.Context, q Query) (Result, DatabaseStats, error) {
	return p.database().Search(ctx, q)
}

// CacheStats reports retained primary pages and cumulative activity.
func (p *PagedReader) CacheStats(ctx context.Context) (PageStats, error) { return p.cache(ctx, false) }

// TrimCache releases retained primary pages and preserves activity counters.
func (p *PagedReader) TrimCache(ctx context.Context) (PageStats, error) { return p.cache(ctx, true) }

func (p *PagedReader) cache(ctx context.Context, trim bool) (PageStats, error) {
	d := p.database()
	if d == nil || d.state == nil {
		return PageStats{}, ErrClosed
	}
	s := d.state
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
	_, err := native.DatabaseCallUntil(check, req, &out, nil)
	if stopped := check(); stopped != nil {
		return PageStats{}, stopped
	}
	return out, err
}
