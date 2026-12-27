package indicis

import (
	"context"

	"github.com/jmylchreest/indicis/go/internal/native"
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
	return native.SnapshotCapabilities(ctx)
}

// DescribeSnapshot checks a caller-retained snapshot. Supply a fresh inventory
// filename to create a JSON Lines inventory or an empty string to skip writing.
func DescribeSnapshot(ctx context.Context, path string, generation uint64, collection, inventory string) (SnapshotContract, error) {
	r, e := native.DescribeSnapshot(ctx, path, generation, collection, inventory)
	return SnapshotContract(r), e
}

// VerifyContract checks required capabilities and recomputes the inventory.
// Keep the same immutable pin through verification and subsequent reads.
func VerifyContract(ctx context.Context, path string, contract SnapshotContract) error {
	return native.VerifyContract(ctx, path, native.SnapshotContract(contract))
}
