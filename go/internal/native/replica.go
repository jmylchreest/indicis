package native

import (
	"context"
	"unicode/utf8"
)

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
	if _, err := DatabaseCall(ctx, req, &out); err != nil {
		return SnapshotReport{}, err
	}
	if err := ctx.Err(); err != nil {
		return SnapshotReport{}, err
	}
	if err := databaseStatus(ctx, out.Failure); err != nil {
		return SnapshotReport{}, err
	}
	if out.Generation != plan.Generation || out.RootDigest != plan.Digest {
		return SnapshotReport{}, ErrInvalid
	}
	return out.SnapshotReport, nil
}
