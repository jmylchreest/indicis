package indicis

import "github.com/jmylchreest/indicis/go/internal/native"

// MemoryBudget limits optional data across collections. Used includes builds
// and charges retained by older readers. Copies share a single budget.
type MemoryBudget = native.Budget

// NewMemoryBudget creates a host-managed pool. Zero disables derived storage.
func NewMemoryBudget(limit uint64) *MemoryBudget { return native.NewBudget(limit) }

// ResidentMemory estimates retained bytes. Shared counts are subsets.
type ResidentMemory = native.Memory

// Memory reports the current view's payload estimates and shared pool usage.
func (r *Resident) Memory() (ResidentMemory, error) {
	if r == nil || r.state == nil {
		return ResidentMemory{}, ErrClosed
	}
	return r.state.Memory()
}
