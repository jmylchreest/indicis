package indicis

import "github.com/jmylchreest/indicis/go/internal/native"

// MemoryBudget limits optional data across collections. Used includes builds
// and charges retained by older readers. Copies share a single budget.
type MemoryBudget = native.Budget

// ResourceLimits caps combined retention, static cache and derived data in bytes.
// A nil Queries leaves the existing per-query limits in effect.
type ResourceLimits = native.ResourceLimits

// StaticQueryLimits sets the shared workspace and per-query decoded input
// and result allowances for static snapshots. All values are bytes.
type StaticQueryLimits = native.StaticQueryLimits

// ResourceUsage reports retained and reserved bytes across attached collections.
type ResourceUsage = native.ResourceUsage

// NewResources creates a shared pool. Zero disables the corresponding resource.
// Inspect Usage for the breakdown. Used counts only retained data and builds.
func NewResources(limits ResourceLimits) *MemoryBudget { return native.NewResources(limits) }

// NewResourcesWithWorkspace caps concurrent collection queries and configured
// static query reservations together. Retention is accounted separately.
func NewResourcesWithWorkspace(limits ResourceLimits, bytes uint64) *MemoryBudget {
	return native.NewResourcesWithWorkspace(limits, bytes)
}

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
