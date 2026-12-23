package indicis

import (
	"context"
	"encoding/json"
	"errors"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// ErrRevoked means the host withdrew access to this view and its pins.
var ErrRevoked = errors.New("indicis: access revoked")

// CompactionBudget limits whole buckets and input and output bytes independently.
type CompactionBudget struct {
	Buckets int    `json:"buckets"`
	Bytes   uint64 `json:"bytes"`
	Force   bool   `json:"force"`
}

// MaintenanceStats reports planning estimates, completed writes and collection counts.
type MaintenanceStats struct {
	Generation, Ticket                                       uint64
	Buckets, Completed, Objects                              int
	InputBytes, ScratchBytes, ReclaimableBytes, WrittenBytes uint64
}

func (s *databaseState) check(ctx context.Context) func() error {
	return func() error {
		if s.revoked.Load() {
			return ErrRevoked
		}
		return ctx.Err()
	}
}

// Revoke immediately denies further reads, including pinned views. Still close all handles.
func (d *Database) Revoke() {
	if d != nil && d.state != nil {
		d.state.revoked.Store(true)
		if d.state.revokeOnce != nil {
			d.state.revokeOnce.Do(func() { close(d.state.revokedCh) })
		}
	}
}

type work struct {
	Kind     string           `json:"kind"`
	Budget   CompactionBudget `json:"budget"`
	Ticket   uint64           `json:"ticket"`
	Expected uint64           `json:"expected"`
	Keep     int              `json:"keep"`
	Apply    bool             `json:"apply"`
}

func (d *Database) maintenance(ctx context.Context, w work, progress func(MaintenanceStats), pin *native.DatabaseID) (MaintenanceStats, error) {
	if d == nil || d.state == nil {
		return MaintenanceStats{}, ErrClosed
	}
	s := d.state
	if w.Kind == "prepare" {
		s.mu.RLock()
		if s.id == 0 {
			s.mu.RUnlock()
			return MaintenanceStats{}, ErrClosed
		}
		s.preparing.Add(1)
		defer s.preparing.Done()
	} else {
		s.mu.Lock()
		defer s.mu.Unlock()
	}
	id := s.id
	if w.Kind == "prepare" {
		s.mu.RUnlock()
	}
	if id == 0 {
		return MaintenanceStats{}, ErrClosed
	}
	req := map[string]any{"op": "database_v1", "action": "maintenance", "id": id, "work": w}
	var reply struct {
		MaintenanceStats
		Failure string
	}
	var out any = &reply
	if pin != nil {
		out = pin
	}
	_, err := native.DatabaseCallUntil(s.check(ctx), req, out, func(data []byte) bool {
		var p MaintenanceStats
		if json.Unmarshal(data, &p) != nil {
			return true
		}
		if progress != nil {
			progress(p)
		}
		return false
	})
	switch reply.Failure {
	case "busy":
		err = ErrBusy
	case "ambiguous":
		err = ErrAmbiguous
	}
	return reply.MaintenanceStats, err
}

// Plan estimates selective compaction without writing.
func (d *Database) Plan(ctx context.Context, b CompactionBudget) (MaintenanceStats, error) {
	return d.maintenance(ctx, work{Kind: "plan", Budget: b}, nil, nil)
}

// Prepare stages a single replacement while reads and writes continue.
// Progress runs synchronously between buckets and must not close this handle.
func (d *Database) Prepare(ctx context.Context, expected uint64, b CompactionBudget, progress func(MaintenanceStats)) (MaintenanceStats, error) {
	return d.maintenance(ctx, work{Kind: "prepare", Budget: b, Expected: expected}, progress, nil)
}

// PublishCompaction consumes the latest ticket if its source is still current.
func (d *Database) PublishCompaction(ctx context.Context, ticket uint64) (MaintenanceStats, error) {
	if d != nil && d.state != nil {
		d.state.writer.Lock()
		defer d.state.writer.Unlock()
	}
	return d.maintenance(ctx, work{Kind: "publish", Ticket: ticket}, nil, nil)
}

// Discard releases a ticket. Collect can later reclaim its unreferenced blocks.
func (d *Database) Discard(ctx context.Context, ticket uint64) error {
	_, err := d.maintenance(ctx, work{Kind: "discard", Ticket: ticket}, nil, nil)
	return err
}

// Collect previews or explicitly applies reclamation, retaining at least one generation.
func (d *Database) Collect(ctx context.Context, expected uint64, keep int, apply bool) (MaintenanceStats, error) {
	return d.maintenance(ctx, work{Kind: "collect", Expected: expected, Keep: keep, Apply: apply}, nil, nil)
}

// Pin keeps a read-only snapshot valid across data writes. Close it to permit collection.
func (d *Database) Pin(ctx context.Context) (*Database, error) {
	var id native.DatabaseID
	_, err := d.maintenance(ctx, work{Kind: "pin"}, nil, &id)
	if err != nil {
		return nil, err
	}
	return &Database{newDatabaseState(id, d.state.revoked, d.state.revokeOnce, d.state.revokedCh)}, nil
}

// Compact reserves one writer turn for a bounded retry after stale preparations.
// Readers still run during the rewrite. Use one maintenance scheduler per handle.
func (d *Database) Compact(ctx context.Context, b CompactionBudget) (MaintenanceStats, error) {
	return d.compact(ctx, b, nil)
}

// CompactIfNeeded reserves one writer turn and publishes only if the Rust
// planner finds work with at least minReclaim estimated reclaimable bytes.
// A skipped call returns the plan with Completed zero and preserves the
// generation. Use Force=false for routine maintenance. The estimate does
// not include manifest overhead or account for pinned generations.
func (d *Database) CompactIfNeeded(ctx context.Context, b CompactionBudget, minReclaim uint64) (MaintenanceStats, error) {
	return d.compact(ctx, b, &minReclaim)
}

func (d *Database) compact(ctx context.Context, b CompactionBudget, minReclaim *uint64) (MaintenanceStats, error) {
	if d == nil || d.state == nil {
		return MaintenanceStats{}, ErrClosed
	}
	d.state.writer.Lock()
	defer d.state.writer.Unlock()
	var generation uint64
	if minReclaim != nil {
		plan, err := d.Plan(ctx, b)
		if err != nil || plan.Buckets == 0 || plan.ReclaimableBytes < *minReclaim {
			return plan, err
		}
		generation = plan.Generation
	} else {
		snapshot, err := d.Stats(ctx)
		if err != nil {
			return MaintenanceStats{}, err
		}
		generation = snapshot.Generation
	}
	job, err := d.Prepare(ctx, generation, b, nil)
	if err != nil {
		return MaintenanceStats{}, err
	}
	result, err := d.maintenance(ctx, work{Kind: "publish", Ticket: job.Ticket}, nil, nil)
	if err != nil {
		_ = d.Discard(context.Background(), job.Ticket)
		return MaintenanceStats{}, err
	}
	job.Generation = result.Generation
	job.Ticket = 0
	return job, nil
}
