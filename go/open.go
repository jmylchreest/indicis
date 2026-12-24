package indicis

import "context"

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

// CollectionReader provides a uniform reader surface over either a PagedReader or a
// full Database view depending on the effective Residency policy.
type CollectionReader struct {
	residency Residency
	paged     *PagedReader
	db        *Database
}

// Open opens a durable collection at path using the requested Residency policy.
// Call Close when done.
func Open(ctx context.Context, path string, opts OpenOptions) (*CollectionReader, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	residency := opts.Residency
	if residency == "" {
		residency = ResidencyBudgeted
	}
	workspace := opts.Workspace
	if workspace == 0 {
		workspace = 4 << 20
	}
	effective := residency
	if residency == ResidencyAutomatic {
		if opts.Budget == 0 {
			effective = ResidencyLazy
		} else {
			effective = ResidencyBudgeted
		}
	}
	switch effective {
	case ResidencyLazy, ResidencyBudgeted:
		cache := opts.Budget
		if effective == ResidencyLazy {
			cache = 0
		}
		p, err := OpenPagedDatabase(ctx, path, PageOptions{
			Cache:     cache,
			Workspace: workspace,
			Shared:    opts.Shared,
		})
		if err != nil {
			return nil, err
		}
		return &CollectionReader{residency: effective, paged: p}, nil
	case ResidencyFull:
		if len(opts.Engines) > 0 || opts.Prepare || opts.Budget > 0 || opts.Shared != nil {
			return nil, ErrUnavailable
		}
		d, err := OpenDatabase(ctx, path)
		if err != nil {
			return nil, err
		}
		return &CollectionReader{residency: effective, db: d}, nil
	default:
		return nil, ErrInvalid
	}
}

// Residency returns the effective retention strategy for this collection.
func (c *CollectionReader) Residency() Residency {
	if c == nil {
		return ""
	}
	return c.residency
}

// Close releases retained resources and the underlying storage lease.
func (c *CollectionReader) Close() {
	if c == nil {
		return
	}
	if c.paged != nil {
		c.paged.Close()
	}
	if c.db != nil {
		c.db.Close()
	}
}

// Search executes a query against the pinned generation.
func (c *CollectionReader) Search(ctx context.Context, q Query) (Result, DatabaseStats, error) {
	if c == nil {
		return Result{}, DatabaseStats{}, ErrClosed
	}
	if c.paged != nil {
		return c.paged.Search(ctx, q)
	}
	if c.db != nil {
		return c.db.Search(ctx, q)
	}
	return Result{}, DatabaseStats{}, ErrClosed
}

// Refresh advances the collection to the latest committed generation where supported.
func (c *CollectionReader) Refresh(ctx context.Context) (uint64, error) {
	if c == nil {
		return 0, ErrClosed
	}
	if c.paged != nil {
		return c.paged.Refresh(ctx)
	}
	if c.db != nil {
		s, err := c.db.Refresh(ctx)
		return s.Generation, err
	}
	return 0, ErrClosed
}
