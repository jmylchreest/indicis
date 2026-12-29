package native

import (
	"context"
	"unicode/utf8"
)

// SnapshotContract identifies one resolved, retained generation.
// Authenticate the complete value before verification.
type SnapshotContract struct {
	Version         uint32   `json:"version"`
	Collection      string   `json:"collection"`
	Generation      uint64   `json:"generation"`
	Manifest        uint8    `json:"manifest"`
	RootDigest      string   `json:"root_digest"`
	RootBytes       uint64   `json:"root_bytes"`
	Required        []string `json:"required"`
	InventoryDigest string   `json:"inventory_digest"`
	Objects         uint64   `json:"objects"`
	StoredBytes     uint64   `json:"stored_bytes"`
	DecodedBytes    uint64   `json:"decoded_bytes"`
}

// SnapshotCapabilities lists the contract v1 requirements this native build supports.
func SnapshotCapabilities(ctx context.Context) ([]string, error) {
	var caps []string
	if _, err := DatabaseCall(ctx, map[string]string{"op": "database_v1", "action": "snapshot_capabilities"}, &caps); err != nil {
		return nil, err
	}
	if len(caps) == 0 {
		return nil, ErrInvalid
	}
	return caps, ctx.Err()
}

// DescribeSnapshot checks a caller-retained snapshot. Supply a fresh inventory
// filename to create a JSON Lines inventory or an empty string to skip writing.
func DescribeSnapshot(ctx context.Context, path string, generation uint64, collection, inventory string) (SnapshotContract, error) {
	if path == "" || !utf8.ValidString(path) || generation == 0 || collection == "" || len(collection) > 1024 || !utf8.ValidString(collection) || !utf8.ValidString(inventory) {
		return SnapshotContract{}, ErrInvalid
	}
	req := struct {
		Op         string `json:"op"`
		Action     string `json:"action"`
		Path       string `json:"path"`
		Generation uint64 `json:"generation"`
		Collection string `json:"collection"`
		Inventory  string `json:"inventory,omitempty"`
	}{"database_v1", "describe_snapshot", path, generation, collection, inventory}
	var out struct {
		SnapshotContract
		Failure string
	}
	if _, err := DatabaseCall(ctx, req, &out); err != nil {
		return SnapshotContract{}, err
	}
	if err := databaseStatus(ctx, out.Failure); err != nil {
		return SnapshotContract{}, err
	}
	if out.Version != 1 || out.Generation != generation || out.Collection != collection || len(out.InventoryDigest) != 64 || len(out.RootDigest) != 64 {
		return SnapshotContract{}, ErrInvalid
	}
	return out.SnapshotContract, nil
}

// VerifyContract checks required capabilities and recomputes the inventory.
// Keep the same immutable pin through verification and subsequent reads.
func VerifyContract(ctx context.Context, path string, contract SnapshotContract) error {
	if path == "" || !utf8.ValidString(path) || !utf8.ValidString(contract.Collection) {
		return ErrInvalid
	}
	req := struct {
		Op       string           `json:"op"`
		Action   string           `json:"action"`
		Path     string           `json:"path"`
		Contract SnapshotContract `json:"contract"`
	}{"database_v1", "verify_contract", path, contract}
	var reply struct {
		SnapshotContract
		Failure string
	}
	if _, err := DatabaseCall(ctx, req, &reply); err != nil {
		return err
	}
	if err := databaseStatus(ctx, reply.Failure); err != nil {
		return err
	}
	if reply.Version != 1 || reply.InventoryDigest != contract.InventoryDigest {
		return ErrInvalid
	}
	return ctx.Err()
}
