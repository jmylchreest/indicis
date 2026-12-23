package native

import "sync/atomic"

type Memory struct {
	Base          uint64
	SharedBase    uint64 `json:"shared_base"`
	Prepared      uint64
	Postings      uint64
	SharedDerived uint64 `json:"shared_derived"`
	PoolUsed      uint64 `json:"pool_used"`
}
type pool struct {
	ID    uint64 `json:"id"`
	Limit uint64 `json:"limit"`
}

var nextBudget atomic.Uint64

type Budget struct{ p pool }

func NewBudget(limit uint64) *Budget { return &Budget{pool{nextBudget.Add(1), limit}} }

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
