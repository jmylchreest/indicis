package indicis

import (
	"context"
	"encoding/json"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// ErrExpiredCursor indicates a changed snapshot, query, scope or invalid token.
var ErrExpiredCursor = native.ErrExpiredCursor

// PartitionStats contains pre-authorisation diagnostics for trusted operators.
type PartitionStats = native.PartitionStats

// PartitionRequest selects one retained generation and a bounded global page.
// Scope identifies the collection and access revision. Repeat the query unchanged.
type PartitionRequest struct {
	Generation              uint64
	Scope                   string
	Query                   Query
	Workers                 int
	DecodedBytes, Workspace uint64
	Cursor                  string
	// Group is a keyword field. Stats and Width select a numeric histogram.
	Group, Stats string
	Width        int64
}

// PartitionSummary describes all matching numeric observations.
type PartitionSummary struct {
	Count              uint64
	Sum                json.Number
	Mean               float64
	Min, Max, P50, P95 int64
	Buckets            map[string]uint64
}

// PartitionResult contains global counts before pagination.
type PartitionResult struct {
	Result
	Generation uint64
	Groups     map[string]uint64
	Summary    *PartitionSummary
}

// PartitionPage carries one page. Next is empty at the end.
type PartitionPage struct {
	Result PartitionResult
	Next   string
	Stats  PartitionStats
}

// SearchPartitions searches a caller-retained, pre-authorised snapshot.
// The caller must keep all dependencies available for the traversal.
func SearchPartitions(ctx context.Context, path string, p PartitionRequest) (PartitionPage, error) {
	return searchPartitions(ctx, path, p, nil)
}

// SearchPartitionsWithAccess restricts scoring, counts and pages to the supplied keys.
func SearchPartitionsWithAccess(ctx context.Context, path string, p PartitionRequest, policy KeyAccess) (PartitionPage, error) {
	scope, access, err := policy.bind(p.Scope)
	if err != nil {
		return PartitionPage{}, err
	}
	p.Scope = scope
	return searchPartitions(ctx, path, p, access)
}

func searchPartitions(ctx context.Context, path string, p PartitionRequest, access *native.Access) (PartitionPage, error) {
	if path == "" || !utf8.ValidString(path) || !utf8.ValidString(p.Scope) || p.Generation == 0 || p.Workers < 1 || p.Workers > 16 {
		return PartitionPage{}, ErrInvalid
	}
	page, err := native.SearchPartitions[PartitionResult](ctx, path, nil, p.wire(), access)
	if err != nil {
		return PartitionPage{}, err
	}
	if page.Result.Generation != p.Generation {
		return PartitionPage{}, ErrInvalid
	}
	return PartitionPage{page.Result, page.Next, page.Stats}, nil
}

func (p PartitionRequest) wire() any {
	type query struct {
		Query
		Group string `json:"group,omitempty"`
		Stats string `json:"stats,omitempty"`
		Width int64  `json:"width,omitempty"`
	}
	return struct {
		Generation uint64 `json:"generation"`
		Scope      string `json:"scope"`
		Query      query  `json:"query"`
		Workers    int    `json:"workers"`
		Decoded    uint64 `json:"decoded_bytes"`
		Workspace  uint64 `json:"workspace"`
		Cursor     string `json:"cursor,omitempty"`
	}{p.Generation, p.Scope, query{p.Query.wire(), p.Group, p.Stats, p.Width}, p.Workers, p.DecodedBytes, p.Workspace, p.Cursor}
}

// PartitionSummaries enables or removes root-level pruning summaries.
// Upgrade all readers before enabling this optional manifest field.
func (d *Database) PartitionSummaries(ctx context.Context, expected uint64, enabled bool) (DatabaseStats, error) {
	if d != nil && d.state != nil {
		d.state.writer.Lock()
		defer d.state.writer.Unlock()
	}
	_, stats, err := d.run(ctx, dbRequest{Action: "partition_summaries", Expected: expected, Enabled: &enabled})
	return stats, err
}

// RankedQuery accepts a total limit over multiple pages, plus legacy analytics.
type RankedQuery struct {
	Query
	Group string `json:"group,omitempty"`
	Stats string `json:"stats,omitempty"`
	Width int64  `json:"width,omitempty"`
}

// RankedBatch describes a fixed, ordered set of queries against a retained
// generation. Keep Scope and Queries unchanged until Next is empty.
type RankedBatch struct {
	Generation   uint64        `json:"generation"`
	Scope        string        `json:"scope"`
	Queries      []RankedQuery `json:"queries"`
	PageSize     int           `json:"page_size"`
	Workers      int           `json:"workers"`
	DecodedBytes uint64        `json:"decoded_bytes"`
	Workspace    uint64        `json:"workspace"`
	Cursor       string        `json:"cursor,omitempty"`
}

// RankedBatchPage carries one query fragment with global counts.
type RankedBatchPage struct {
	Index int
	PartitionPage
}

// SearchRankedBatch returns a single page. The caller retains the pre-authorised
// snapshot until traversal completes. Each page can fail independently.
func SearchRankedBatch(ctx context.Context, path string, b RankedBatch) (RankedBatchPage, error) {
	return searchRankedBatch(ctx, path, b, nil)
}

// SearchRankedBatchWithAccess restricts scoring, counts and pages to the supplied keys.
func SearchRankedBatchWithAccess(ctx context.Context, path string, b RankedBatch, policy KeyAccess) (RankedBatchPage, error) {
	scope, access, err := policy.bind(b.Scope)
	if err != nil {
		return RankedBatchPage{}, err
	}
	b.Scope = scope
	return searchRankedBatch(ctx, path, b, access)
}

func searchRankedBatch(ctx context.Context, path string, b RankedBatch, access *native.Access) (RankedBatchPage, error) {
	if path == "" || !utf8.ValidString(path) || !utf8.ValidString(b.Scope) || b.Generation == 0 {
		return RankedBatchPage{}, ErrInvalid
	}
	b.Queries = append([]RankedQuery(nil), b.Queries...)
	for i := range b.Queries {
		b.Queries[i].Query = b.Queries[i].Query.wire()
	}
	page, err := native.RankedBatch[RankedBatchPage](ctx, path, b, access)
	if err != nil {
		return RankedBatchPage{}, err
	}
	if page.Result.Generation != b.Generation || page.Index < 0 || page.Index >= len(b.Queries) {
		return RankedBatchPage{}, ErrInvalid
	}
	return page, nil
}
