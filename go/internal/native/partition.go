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

type Placement struct {
	Digest     string              `json:"digest"`
	Roots      []string            `json:"roots"`
	Partitions map[uint64][]string `json:"partitions"`
}

type PartitionReply[R any] struct {
	Failure                   string
	Result                    R
	Next                      string
	Stats                     PartitionStats
	Attempts, Bytes, Failures uint64
}

func SearchPartitions[R any](ctx context.Context, path string, placement *Placement, request PartitionRequest, access *Access) (PartitionReply[R], error) {
	var zero, reply PartitionReply[R]
	req := struct {
		Op        string     `json:"op"`
		Action    string     `json:"action"`
		Path      string     `json:"path,omitempty"`
		Placement *Placement `json:"placement,omitempty"`
		Request   any        `json:"request"`
		Access    *Access    `json:"access,omitempty"`
	}{"database_v1", "search_partitions", path, placement, request, access}
	if placement != nil {
		req.Action = "search_placed"
	}
	if access != nil {
		req.Action = "restricted_partitions"
	}
	if _, err := DatabaseCall(ctx, req, &reply); err != nil {
		return zero, err
	}
	if err := ctx.Err(); err != nil {
		return zero, err
	}
	if err := databaseStatus(ctx, reply.Failure); err != nil {
		return zero, err
	}
	return reply, nil
}

func RankedBatch[R any](ctx context.Context, path string, request any, access *Access) (R, error) {
	var zero R
	var reply struct {
		Failure string
		Page    R `json:"page"`
	}
	req := struct {
		Op      string  `json:"op"`
		Action  string  `json:"action"`
		Path    string  `json:"path"`
		Request any     `json:"request"`
		Access  *Access `json:"access,omitempty"`
	}{"database_v1", "ranked_batch", path, request, access}
	if access != nil {
		req.Action = "restricted_batch"
	}
	if _, err := DatabaseCall(ctx, req, &reply); err != nil {
		return zero, err
	}
	if err := ctx.Err(); err != nil {
		return zero, err
	}
	if err := databaseStatus(ctx, reply.Failure); err != nil {
		return zero, err
	}
	return reply.Page, nil
}

type Access map[string][]string

type PartitionRequest struct {
	Generation uint64 `json:"generation"`
	Scope      string `json:"scope"`
	Query      any    `json:"query"`
	Workers    int    `json:"workers"`
	Decoded    uint64 `json:"decoded_bytes"`
	Workspace  uint64 `json:"workspace"`
	Cursor     string `json:"cursor,omitempty"`
}
