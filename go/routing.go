package indicis

import (
	"context"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// Partition reports the stable leaf ID, optional parent ID, bit depth and live row and block counts.
type Partition = native.Partition

// Routing describes every logical leaf in a committed generation.
type Routing = native.Routing

// Routing returns the durable writer's current map, including empty leaves.
func (d *Database) Routing(ctx context.Context) (Routing, error) {
	if d == nil || d.state == nil {
		return Routing{}, ErrClosed
	}
	s := d.state
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.id == 0 {
		return Routing{}, ErrClosed
	}
	routing, _, err := native.ReadRouting(s.check(ctx), s.id, nil)
	return routing, err
}

// PartitionLocation identifies the logical owner of a key at one generation.
type PartitionLocation = native.PartitionLocation

// Locate attributes traffic to a partition without reading the record.
func (d *Database) Locate(ctx context.Context, key Key) (PartitionLocation, error) {
	if d == nil || d.state == nil {
		return PartitionLocation{}, ErrClosed
	}
	if !utf8.ValidString(key.Namespace) || !utf8.ValidString(key.ID) {
		return PartitionLocation{}, ErrInvalid
	}
	s := d.state
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.id == 0 {
		return PartitionLocation{}, ErrClosed
	}
	_, location, err := native.ReadRouting(s.check(ctx), s.id, (*native.Key)(&key))
	return location, err
}

// SplitPartition upgrades the durable store to version 3 and splits a single leaf.
// Upgrade all readers before the first split.
func (d *Database) SplitPartition(ctx context.Context, expected, leaf uint64) (DatabaseStats, error) {
	return d.repartition(ctx, "split_partition", expected, leaf)
}

// MergePartition combines two leaf siblings. Use their parent ID from Routing.
func (d *Database) MergePartition(ctx context.Context, expected, parent uint64) (DatabaseStats, error) {
	return d.repartition(ctx, "merge_partition", expected, parent)
}

func (d *Database) repartition(ctx context.Context, action string, expected, id uint64) (DatabaseStats, error) {
	if d != nil && d.state != nil {
		d.state.writer.Lock()
		defer d.state.writer.Unlock()
	}
	_, stats, err := d.run(ctx, dbRequest{Action: action, Expected: expected, Partition: &id})
	return stats, err
}
