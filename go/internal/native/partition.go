package native

import (
	"context"
	"errors"
)

var ErrExpiredCursor = errors.New("indicis: partition cursor expired")

type PartitionStats struct {
	Partitions, Pruned, Workers, Directories, Blocks, Workspace uint64
	SubtreesPruned                                              uint64 `json:"subtrees_pruned"`
	DecodedBytes                                                uint64 `json:"decoded_bytes"`
}

func SearchPartitions[R any](ctx context.Context, path string, request any) (R, string, PartitionStats, error) {
	var zero R
	req := struct {
		Op      string `json:"op"`
		Action  string `json:"action"`
		Path    string `json:"path"`
		Request any    `json:"request"`
	}{"database_v1", "search_partitions", path, request}
	var reply struct {
		Failure string
		Result  R
		Next    string
		Stats   PartitionStats
	}
	if _, err := DatabaseCall(ctx, req, &reply); err != nil {
		return zero, "", PartitionStats{}, err
	}
	if err := ctx.Err(); err != nil {
		return zero, "", PartitionStats{}, err
	}
	if reply.Failure == "expired" {
		return zero, "", PartitionStats{}, ErrExpiredCursor
	}
	if reply.Failure != "" {
		return zero, "", PartitionStats{}, ErrInvalid
	}
	return reply.Result, reply.Next, reply.Stats, nil
}
