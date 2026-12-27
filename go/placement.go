package indicis

import (
	"context"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// Placement lists trusted root and per-leaf directories in preference order.
// Authenticate Digest and retain the selected files throughout each call.
type Placement = native.Placement

// ReplicaTransfer selects populated primary leaves and caps new stored bytes.
type ReplicaTransfer struct {
	Generation uint64   `json:"generation"`
	Digest     string   `json:"digest"`
	Partitions []uint64 `json:"partitions"`
	Budget     uint64   `json:"budget"`
}

// StageReplica copies primary search data into a dedicated plaintext directory.
// Publish the host placement only after all transfers succeed.
func StageReplica(ctx context.Context, source, destination string, plan ReplicaTransfer) (SnapshotReport, error) {
	if source == "" || destination == "" || !utf8.ValidString(source) || !utf8.ValidString(destination) || len(plan.Digest) != 64 || plan.Generation == 0 {
		return SnapshotReport{}, ErrInvalid
	}
	if plan.Partitions == nil {
		plan.Partitions = []uint64{}
	}
	req := struct {
		Op          string          `json:"op"`
		Action      string          `json:"action"`
		Path        string          `json:"path"`
		Destination string          `json:"destination"`
		Plan        ReplicaTransfer `json:"plan"`
	}{"database_v1", "stage_replica", source, destination, plan}
	var out struct {
		SnapshotReport
		Failure string
	}
	if _, err := native.DatabaseCall(ctx, req, &out); err != nil {
		return SnapshotReport{}, err
	}
	if err := ctx.Err(); err != nil {
		return SnapshotReport{}, err
	}
	if out.Failure == "busy" {
		return SnapshotReport{}, ErrBusy
	}
	if out.Failure != "" || out.Generation != plan.Generation || out.RootDigest != plan.Digest {
		return SnapshotReport{}, ErrInvalid
	}
	return out.SnapshotReport, nil
}

// PlacedPage includes physical object requests, returned bytes and failed attempts.
type PlacedPage struct {
	PartitionPage
	Attempts, Bytes, Failures uint64
}

// SearchPlaced searches a pre-authorised snapshot across trusted file replicas.
// Never accept a placement from an untrusted query.
func SearchPlaced(ctx context.Context, placement Placement, p PartitionRequest) (PlacedPage, error) {
	return searchPlaced(ctx, placement, p, nil)
}

// SearchPlacedWithAccess restricts scoring, counts and pages to the supplied keys.
func SearchPlacedWithAccess(ctx context.Context, placement Placement, p PartitionRequest, policy KeyAccess) (PlacedPage, error) {
	scope, access, err := policy.bind(p.Scope)
	if err != nil {
		return PlacedPage{}, err
	}
	p.Scope = scope
	return searchPlaced(ctx, placement, p, access)
}

func searchPlaced(ctx context.Context, placement Placement, p PartitionRequest, access *native.Access) (PlacedPage, error) {
	valid := func(paths []string) bool {
		if len(paths) == 0 {
			return false
		}
		for _, path := range paths {
			if path == "" || !utf8.ValidString(path) {
				return false
			}
		}
		return true
	}
	if !valid(placement.Roots) || !utf8.ValidString(p.Scope) || len(placement.Digest) != 64 {
		return PlacedPage{}, ErrInvalid
	}
	for _, paths := range placement.Partitions {
		if !valid(paths) {
			return PlacedPage{}, ErrInvalid
		}
	}
	if placement.Partitions == nil {
		placement.Partitions = map[uint64][]string{}
	}
	page, err := native.SearchPartitions[PartitionResult](ctx, "", &placement, p.wire(), access)
	if err != nil {
		return PlacedPage{}, err
	}
	if page.Result.Generation != p.Generation {
		return PlacedPage{}, ErrInvalid
	}
	return PlacedPage{PartitionPage{page.Result, page.Next, page.Stats}, page.Attempts, page.Bytes, page.Failures}, nil
}
