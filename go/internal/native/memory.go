package native

import "sync/atomic"

type Memory struct {
	Base             uint64
	SharedBase       uint64 `json:"shared_base"`
	Prepared         uint64
	Postings         uint64
	SharedDerived    uint64 `json:"shared_derived"`
	PoolUsed         uint64 `json:"pool_used"`
	OffloadBytes     uint64 `json:"offload_bytes"`
	Offloads         uint64 `json:"offloads"`
	Reloads          uint64 `json:"reloads"`
	OffloadFallbacks uint64 `json:"offload_fallbacks"`
}

// ResourceLimits sets independent byte ceilings. Zero allows no storage
// in that category. A nil Queries keeps the standard static query limits.
type ResourceLimits struct {
	Retained    uint64             `json:"retained"`
	StaticCache uint64             `json:"static_cache"`
	Derived     uint64             `json:"derived"`
	Queries     *StaticQueryLimits `json:"queries,omitempty"`
}

// StaticQueryLimits reserves Decoded plus Results per active static query.
// Workspace is the aggregate allowance, separate from retention.
type StaticQueryLimits struct {
	Workspace uint64 `json:"workspace"`
	Decoded   uint64 `json:"decoded"`
	Results   uint64 `json:"results"`
}

// ResourceUsage reports current retention charges and query reservations.
type ResourceUsage struct {
	Collections uint64
	Primary     uint64
	StaticCache uint64 `json:"static_cache"`
	Derived     uint64
	Decoded     uint64
	Results     uint64
}

type pool struct {
	Admission []any           `json:"admission,omitempty"`
	ID        uint64          `json:"id"`
	Limit     *uint64         `json:"limit,omitempty"`
	Limits    *ResourceLimits `json:"limits,omitempty"`
}

var nextBudget atomic.Uint64

type Budget struct{ p pool }

func NewBudget(limit uint64) *Budget { return &Budget{pool{ID: nextBudget.Add(1), Limit: &limit}} }

// NewResources copies the configuration so callers cannot change a live pool.
func NewResources(limits ResourceLimits) *Budget {
	if limits.Queries != nil {
		q := *limits.Queries
		limits.Queries = &q
	}
	// A legacy library requires limit. Omit it so unsupported limits fail closed.
	return &Budget{pool{ID: nextBudget.Add(1), Limits: &limits}}
}

// NewResourcesWithWorkspace uses a distinct descriptor so older libraries reject it.
func NewResourcesWithWorkspace(limits ResourceLimits, bytes uint64) *Budget {
	b := NewResources(limits)
	b.p.Admission = []any{*b.p.Limits, bytes}
	b.p.Limits = nil
	return b
}

// Usage returns a consistent breakdown across attached snapshots.
func (b *Budget) Usage() (ResourceUsage, error) {
	var out ResourceUsage
	if b == nil || b.p.ID == 0 {
		return out, ErrInvalid
	}
	err := call(struct {
		operation
		Pool pool `json:"pool"`
	}{operation{"ranked", "resources", 0}, b.p}, nil, &out)
	return out, err
}

// Descriptor supplies the same pool identity to the host database ABI.
func (b *Budget) Descriptor() (any, error) {
	if b == nil {
		return nil, nil
	}
	if b.p.ID == 0 {
		return nil, ErrInvalid
	}
	return b.p, nil
}
func (b *Budget) Used() (uint64, error) {
	if b == nil || b.p.ID == 0 {
		return 0, ErrInvalid
	}
	var n uint64
	err := call(struct {
		operation
		Pool pool `json:"pool"`
	}{operation{"ranked", "usage", 0}, b.p}, nil, &n)
	return n, err
}
func (r *Resident) Memory() (Memory, error) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	if r.id == 0 {
		return Memory{}, ErrClosed
	}
	var m Memory
	err := call(operation{"ranked", "memory", r.id}, nil, &m)
	return m, err
}
