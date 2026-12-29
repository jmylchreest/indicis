// Package indicis binds the Rust search engine through purego.
package indicis

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"os/exec"
	"path/filepath"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// Client uses embedded Rust by default. Set Binary to a trusted absolute CLI path to run a subprocess.
type Client struct {
	Binary  string
	Weights map[string]any
}

// Record is an already authorised record.
type Record struct {
	Tags      map[string][]string  `json:"tags,omitempty"`
	Metrics   map[string][]int64   `json:"metrics,omitempty"`
	Nulls     []string             `json:"nulls,omitempty"`
	Namespace string               `json:"namespace"`
	ID        string               `json:"id"`
	Text      string               `json:"text"`
	Time      int64                `json:"time,omitempty"`
	Fields    map[string]string    `json:"fields,omitempty"`
	Numbers   map[string]int64     `json:"numbers,omitempty"`
	Blobs     Blobs                `json:"blobs,omitempty"`
	Vectors   map[string][]float32 `json:"vectors,omitempty"`
}

// Query uses literal matching by default.
type Query struct {
	// Explain requests per-hit score accounting for a page of at most 128 hits.
	Explain   bool           `json:"explain,omitempty"`
	Select    []string       `json:"select,omitempty"`
	Facets    []string       `json:"facets,omitempty"`
	Aggregate *Aggregate     `json:"aggregate,omitempty"`
	Highlight bool           `json:"highlight,omitempty"`
	Context   map[string]any `json:"context,omitempty"`
	Offset    int            `json:"offset,omitempty"`
	Analyser  any            `json:"analyzer,omitempty"`
	// Subsequence ranks ordered identifier abbreviations against primary text.
	Subsequence bool `json:"subsequence,omitempty"`
	Fuzzy       bool `json:"fuzzy,omitempty"`

	Text       string   `json:"text"`
	Syntax     bool     `json:"syntax,omitempty"`
	Namespaces []string `json:"namespaces"`
	Order      string   `json:"order,omitempty"`
	Distinct   bool     `json:"distinct,omitempty"`
	// A typed nil map[string]any is equivalent to an omitted filter.
	// An allocated but empty predicate remains invalid.
	Filter any     `json:"filter,omitempty"`
	Limit  int     `json:"limit,omitempty"`
	Vector *Vector `json:"vector,omitempty"`
}

// Aggregate groups matching records by successive public fields.
type Aggregate struct {
	By     []string `json:"by"`
	Metric string   `json:"metric,omitempty"`
}

// Bucket holds a group summary. Sum may exceed the int64 range.
type Bucket struct {
	Count, Observations int
	Sum                 json.Number
	Min, Max            *int64
	Children            map[string]Bucket
}

// Vector supplies the target field and metric.
type Vector struct {
	Field  string    `json:"field"`
	Values []float32 `json:"values"`
	Metric string    `json:"metric"`
}

// Span identifies a half-open byte range in the original UTF-8 field.
type Span struct {
	Field      string
	Start, End int
}

// Hit contains keys and scores, with optional offsets and contextual contributions.
type Hit struct {
	Explanation   *Explanation `json:"explanation,omitempty"`
	Fields        map[string]json.RawMessage
	Spans         []Span
	Context       map[string]float64
	Namespace, ID string
	Score         float64
	Frequency     int
}

// Result counts occurrences before pagination.
type Result struct {
	Facets        map[string]map[string]int
	Aggregate     *Bucket
	Total, Unique int
	Hits          []Hit
}

// Search checks cancellation at native call boundaries. Cancellation stops an explicit CLI process.
func (c Client) Search(ctx context.Context, records []Record, queries ...Query) ([]Result, error) {
	if c.Binary == "" {
		return (NativeClient{Weights: c.Weights}).Search(ctx, records, queries...)
	}
	if !filepath.IsAbs(c.Binary) || len(queries) > 128 {
		return nil, errors.New("invalid client request")
	}
	payload, err := encode(c.Weights, records, queries)
	if err != nil {
		return nil, err
	}
	defer clear(payload)
	cmd := exec.CommandContext(ctx, c.Binary, "run")
	cmd.Stdin = bytes.NewReader(payload)
	var output bytes.Buffer
	defer func() { clear(output.Bytes()) }()
	cmd.Stdout = &output
	if err := cmd.Run(); err != nil {
		if ctx.Err() != nil {
			return nil, ctx.Err()
		}
		return nil, errors.New("search failed")
	}
	return decode(output.Bytes(), len(queries))
}

// An interface holding a nil map otherwise serialises as filter:null,
// which is not a valid Rust predicate. Never discard a non-nil predicate.
func (q Query) wire() Query {
	if m, ok := q.Filter.(map[string]any); ok && m == nil {
		q.Filter = nil
	}
	return q
}

func wireQueries(queries []Query) []Query {
	for i, q := range queries {
		if q.Filter != nil && q.wire().Filter == nil {
			out := append([]Query(nil), queries...)
			for j := i; j < len(out); j++ {
				out[j] = out[j].wire()
			}
			return out
		}
	}
	return queries
}

func encode(weights map[string]any, records []Record, queries []Query) ([]byte, error) {
	return encodeBatch(weights, records, queries, false)
}

func encodeBatch(weights map[string]any, records []Record, queries []Query, framed bool) ([]byte, error) {
	if len(queries) > 128 {
		return nil, ErrLimit
	}
	if records == nil {
		records = []Record{}
	}
	if queries == nil {
		queries = []Query{}
	}
	var rows []native.BlobRow
	for i := range records {
		if len(records[i].Blobs) > 0 && !records[i].validText() {
			return nil, ErrInvalid
		}
	}
	if framed {
		records, rows = detachBlobs(records)
	}
	request := struct {
		Queries []Query         `json:"queries"`
		Records []Record        `json:"records"`
		Version int             `json:"version"`
		Weights *map[string]any `json:"weights,omitempty"`
	}{Queries: wireQueries(queries), Records: records, Version: 1}
	if weights != nil {
		request.Weights = &weights
	}
	payload, err := native.MarshalRequest(native.Frame{Metadata: request, Rows: rows, Limit: 64 << 20})
	if errors.Is(err, ErrLimit) {
		return nil, ErrLimit
	}
	if err != nil {
		return nil, ErrInvalid
	}
	if len(payload) > 64<<20 {
		clear(payload)
		return nil, ErrLimit
	}
	return payload, nil
}

func decode(raw []byte, n int) ([]Result, error) {
	var results []Result
	if json.Unmarshal(raw, &results) != nil || len(results) != n {
		return nil, errors.New("invalid search response")
	}
	return results, nil
}
