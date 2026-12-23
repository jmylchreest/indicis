// SPDX-License-Identifier: MIT
package search

import (
	"bytes"
	"io/fs"
	"strings"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// CacheStats describes the decoded object cache. Used and Limit are charged
// bytes. Mode is "lazy", "budgeted" or "full". Pinned is the portion of Used
// held by active references. Decoded totals successful object decodes in bytes.
// Coalesced counts successful concurrent joins. Loading and Waiting are current
// loads and pending subscriptions. PoolUsed includes other collections.
// Hits, Misses, Evictions (including trims) and Bypasses are cumulative.
type CacheStats = native.StaticCacheStats

// OpenBudgeted compiles a static manifest once and retains decoded objects up
// to budget bytes of estimated charges. Zero disables object retention.
// The manifest, transient allocations and query workspace are outside the budget.
// Keep fsys immutable, authorised and available for the reader's lifetime.
// Use a new reader after changing publication or permissions. Close when done.
func OpenBudgeted(fsys fs.FS, name string, budget uint64) (*Reader, error) {
	if fsys == nil {
		return nil, ErrInvalid
	}
	return OpenBudgetedSource(func(path string) ([]byte, error) { return readObject(fsys, path) }, name, budget)
}

// ObjectLoader reads one immutable object by publication-relative path.
// It must support concurrent calls and return bytes that remain valid after
// return. Copy values borrowed from transactions before closing them.
type ObjectLoader func(path string) ([]byte, error)

// OpenBudgetedSource is OpenBudgeted for object stores. Bind get to a single
// authorised generation. Load the manifest from the same generation as its shards.
func OpenBudgetedSource(get ObjectLoader, name string, budget uint64) (*Reader, error) {
	return OpenSourceWithCache(get, name, CacheOptions{Limit: budget})
}

// OpenAuto preloads query objects if the publication fits the supplied cache
// budget. Keep fsys immutable and available even after a full preload.
func OpenAuto(fsys fs.FS, name string, budget uint64) (*Reader, error) {
	if fsys == nil {
		return nil, ErrInvalid
	}
	return OpenAutoSource(func(path string) ([]byte, error) { return readObject(fsys, path) }, name, budget)
}

// OpenAutoSource selects lazy, budgeted or full retention for a single generation.
// Unlike OpenBudgetedSource it may call the loader for objects during open.
func OpenAutoSource(get ObjectLoader, name string, budget uint64) (*Reader, error) {
	return OpenSourceWithCache(get, name, CacheOptions{Limit: budget, Automatic: true})
}

// MemoryBudget is the same pool accepted by indicis.ResidentOptions.Shared.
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

// NewMemoryBudget limits total retained charges across all attached collections.
func NewMemoryBudget(limit uint64) *MemoryBudget { return native.NewBudget(limit) }

// CacheOptions limits a single snapshot and optionally attaches a host pool.
type CacheOptions struct {
	Limit     uint64
	Automatic bool
	Shared    *MemoryBudget
}

// OpenWithCache opens an immutable filesystem snapshot under both limits.
func OpenWithCache(fsys fs.FS, name string, opts CacheOptions) (*Reader, error) {
	if fsys == nil {
		return nil, ErrInvalid
	}
	return OpenSourceWithCache(func(path string) ([]byte, error) { return readObject(fsys, path) }, name, opts)
}

// OpenSourceWithCache isolates each generation's objects and pending reads.
// Only accounting is shared. See ObjectLoader for lifetime requirements.
func OpenSourceWithCache(get ObjectLoader, name string, opts CacheOptions) (*Reader, error) {
	if get == nil {
		return nil, ErrInvalid
	}
	files := objects{}
	load := func(path string) ([]byte, error) {
		if !fs.ValidPath(path) || strings.ContainsAny(path, "\\:") {
			return nil, fs.ErrInvalid
		}
		if data, ok := files[path]; ok {
			return data, nil
		}
		data, err := get(path)
		if err != nil {
			return nil, err
		}
		if len(data) > maxObject {
			return nil, ErrLimit
		}
		if path == name {
			files[name] = bytes.Clone(data)
		}
		return data, nil
	}
	reader, err := native.OpenCached(name, opts.Limit, load, opts.Automatic, opts.Shared)
	if err != nil {
		return nil, err
	}
	return &Reader{base: &Index{name: name, files: files, reader: reader, count: reader.Count}}, nil
}

// CacheStats reports the snapshot's cache counters, or ErrInvalid for other modes.
func (r *Reader) CacheStats() (CacheStats, error) {
	return r.base.reader.StaticCache(false)
}

// TrimCache drops idle cached objects and returns the remaining charges.
// Active queries keep their references. Returns ErrInvalid for other modes.
func (r *Reader) TrimCache() (CacheStats, error) {
	return r.base.reader.StaticCache(true)
}
