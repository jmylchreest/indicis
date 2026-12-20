// Package indicis runs bounded batches through the local Rust CLI.
package indicis

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"os/exec"
	"path/filepath"
)

// Client runs one process per batch. Binary must be a trusted absolute path.
type Client struct {
	Binary  string
	Weights map[string]any
}

// Record is an already authorised record.
type Record struct {
	Namespace string               `json:"namespace"`
	ID        string               `json:"id"`
	Text      string               `json:"text"`
	Time      int64                `json:"time,omitempty"`
	Fields    map[string]string    `json:"fields,omitempty"`
	Numbers   map[string]int64     `json:"numbers,omitempty"`
	Vectors   map[string][]float32 `json:"vectors,omitempty"`
}

// Query uses literal matching by default.
type Query struct {
	Text       string   `json:"text"`
	Syntax     bool     `json:"syntax,omitempty"`
	Namespaces []string `json:"namespaces"`
	Order      string   `json:"order,omitempty"`
	Distinct   bool     `json:"distinct,omitempty"`
	Filter     any      `json:"filter,omitempty"`
	Limit      int      `json:"limit,omitempty"`
	Vector     *Vector  `json:"vector,omitempty"`
}

// Vector supplies the target field and metric.
type Vector struct {
	Field  string    `json:"field"`
	Values []float32 `json:"values"`
	Metric string    `json:"metric"`
}

// Hit contains keys and scores only.
type Hit struct {
	Namespace, ID string
	Score         float64
	Frequency     int
}

// Result counts occurrences before pagination.
type Result struct {
	Total, Unique int
	Hits          []Hit
}

// Search sends the batch over stdin. A cancelled context stops the CLI.
func (c Client) Search(ctx context.Context, records []Record, queries ...Query) ([]Result, error) {
	if !filepath.IsAbs(c.Binary) || len(queries) > 128 {
		return nil, errors.New("invalid client request")
	}
	if records == nil {
		records = []Record{}
	}
	if queries == nil {
		return []Result{}, nil
	}
	request := map[string]any{"version": 1, "queries": queries, "records": records}
	if c.Weights != nil {
		request["weights"] = c.Weights
	}
	payload, err := json.Marshal(request)
	if err != nil {
		return nil, errors.New("invalid request")
	}
	defer clear(payload)
	if len(payload) > 64<<20 {
		return nil, errors.New("request too large")
	}
	cmd := exec.CommandContext(ctx, c.Binary, "run")
	cmd.Stdin = bytes.NewReader(payload)
	var output bytes.Buffer
	cmd.Stdout = &output
	if err := cmd.Run(); err != nil {
		if ctx.Err() != nil {
			return nil, ctx.Err()
		}
		return nil, errors.New("search failed")
	}
	var results []Result
	if json.Unmarshal(output.Bytes(), &results) != nil || len(results) != len(queries) {
		return nil, errors.New("invalid search response")
	}
	return results, nil
}
