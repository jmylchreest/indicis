package indicis

import (
	"context"
	"crypto/sha256"
	"encoding/binary"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// RangeRoot returns the v4 routing root for planning independent write batches.
// It stays stable across leaf splits. Use Locate for the current leaf.
// Only group edits across checkpoints when intermediate visibility permits it.
func RangeRoot(key Key) (uint64, error) {
	if !key.validText() || len(key.Namespace) == 0 || len(key.Namespace) > 256 || len(key.ID) == 0 || len(key.ID) > 1024 {
		return 0, ErrInvalid
	}
	// Match durable/routing.rs, including the namespace length in bytes.
	h := sha256.New()
	var length [8]byte
	binary.LittleEndian.PutUint64(length[:], uint64(len(key.Namespace)))
	h.Write(length[:])
	h.Write([]byte(key.Namespace))
	h.Write([]byte(key.ID))
	var sum [sha256.Size]byte
	return uint64(h.Sum(sum[:0])[0] & 31), nil
}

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

// SplitPartition splits a leaf, preserving version 4 or upgrading older stores to version 3.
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

// CommitRanges takes the exclusive file writer lease and opts into version 4.
// Close existing writers first. An empty batch upgrades without changing rows.
// Check the published generation before retrying after an I/O failure.
func CommitRanges(ctx context.Context, path string, expected uint64, changes Changes) (uint64, error) {
	return runRanges(ctx, "commit_ranges", path, expected, changes)
}

// JournalRanges stages one durable successor. It remains invisible until RecoverRanges.
// Upgrade all writers first. Pending publication blocks other writers.
func JournalRanges(ctx context.Context, path string, expected uint64, changes Changes) (uint64, error) {
	return runRanges(ctx, "journal_ranges", path, expected, changes)
}

// RecoverRanges verifies and publishes a staged successor or returns the current generation.
func RecoverRanges(ctx context.Context, path string) (uint64, error) {
	return runRanges(ctx, "recover_ranges", path, 0, Changes{})
}

func runRanges(ctx context.Context, action, path string, expected uint64, changes Changes) (uint64, error) {
	if path == "" || !utf8.ValidString(path) || (expected == 0 && action != "recover_ranges") || !changes.validText() {
		return 0, ErrInvalid
	}
	n, _, err := native.ApplyRanges(ctx, action, path, expected, changes.frame(), nil, 0, 0)
	return n, err
}

// ExtendRanges coalesces replacements and deletions into a shared 64 MiB
// pending log. RecoverRanges publishes all batches as one successor.
func ExtendRanges(ctx context.Context, path string, expected uint64, changes Changes) (uint64, error) {
	return runRanges(ctx, "extend_ranges", path, expected, changes)
}

// LogRanges syncs one pending v4 batch before merging. Call RecoverRanges
// to publish it. Readers see the prior committed state until publication.
func LogRanges(ctx context.Context, path string, expected uint64, changes Changes) (uint64, error) {
	return runRanges(ctx, "log_ranges", path, expected, changes)
}

// PackCompaction reports file lengths for the selected packs. External
// copies and open readers can keep the original files allocated.
type PackCompaction struct {
	Packs       uint64 `json:"packs"`
	Members     uint64 `json:"members"`
	BeforeBytes uint64 `json:"before_bytes"`
	AfterBytes  uint64 `json:"after_bytes"`
}

// CompactPacks checks a batch of directory names after generation collection.
// One surviving name selects its entire pack. Use apply=false for a preview.
// A partial run can be retried without changing generation identities.
func CompactPacks(ctx context.Context, path string, names []string, apply bool) (PackCompaction, error) {
	var report PackCompaction
	if err := ctx.Err(); err != nil {
		return report, err
	}
	if path == "" || !utf8.ValidString(path) {
		return report, ErrInvalid
	}
	if len(names) == 0 {
		return report, nil
	}
	err := native.Compact(ctx, path, names, apply, 0, &report)
	return report, err
}

// PackCompactionStep counts input names consumed, including skipped names,
// and reports completed replacements. LocatorBytes excludes replacement packs.
// Sync counts cover this step only. Older native builds omit these counters.
type PackCompactionStep struct {
	Consumed       int            `json:"consumed"`
	Report         PackCompaction `json:"report"`
	LocatorBytes   uint64         `json:"locator_bytes"`
	FileSyncs      uint64         `json:"file_syncs"`
	DirectorySyncs uint64         `json:"directory_syncs"`
}

// CompactPacksStep applies at most maxPacks replacements and releases the
// writer lease. Pass a bounded slice to limit scanning. On success resume at
// names[step.Consumed:]. On error retry the same slice. Refresh the directory
// listing after concurrent changes to include newly eligible packs.
func CompactPacksStep(ctx context.Context, path string, names []string, maxPacks uint64) (PackCompactionStep, error) {
	var step PackCompactionStep
	if err := ctx.Err(); err != nil {
		return step, err
	}
	if path == "" || !utf8.ValidString(path) || maxPacks == 0 {
		return step, ErrInvalid
	}
	if len(names) == 0 {
		return step, nil
	}
	err := native.Compact(ctx, path, names, false, maxPacks, &step)
	if err != nil {
		return PackCompactionStep{}, err
	}
	if step.Consumed < 1 || step.Consumed > len(names) || step.Report.Packs > maxPacks {
		return PackCompactionStep{}, ErrInvalid
	}
	return step, nil
}

// ClusterKeys groups the blocks containing up to 32 hot keys into one pack.
// The scan budget counts encoded block bytes. All neighbouring rows in those
// blocks travel together. The operation preserves the logical generation.
func ClusterKeys(ctx context.Context, path string, expected uint64, keys []Key, scanBytes uint64) (string, error) {
	if path == "" || !utf8.ValidString(path) || expected == 0 || len(keys) == 0 || len(keys) > 32 {
		return "", ErrInvalid
	}
	for _, key := range keys {
		if !key.validText() {
			return "", ErrInvalid
		}
	}
	req := struct {
		Op        string `json:"op"`
		Action    string `json:"action"`
		Path      string `json:"path"`
		Expected  uint64 `json:"expected"`
		Keys      []Key  `json:"keys"`
		ScanBytes uint64 `json:"scan_bytes"`
	}{"database_v1", "cluster_keys", path, expected, keys, scanBytes}
	var name string
	if _, err := native.DatabaseCall(ctx, req, &name); err != nil {
		return "", err
	}
	return name, nil
}

// ReplicatePack copies a complete verified pack to a trusted replica directory.
// The host controls placement and publishes routing after staging succeeds.
func ReplicatePack(ctx context.Context, path, destination, name string) error {
	if path == "" || destination == "" || !utf8.ValidString(path) || !utf8.ValidString(destination) || !utf8.ValidString(name) {
		return ErrInvalid
	}
	var ok bool
	_, err := native.DatabaseCall(ctx, map[string]string{"op": "database_v1", "action": "replicate_pack", "path": path, "destination": destination, "name": name}, &ok)
	if err == nil && !ok {
		return ErrInvalid
	}
	return err
}
