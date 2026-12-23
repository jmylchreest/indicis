// SPDX-License-Identifier: MIT
package search

import (
	"encoding/json"
	"fmt"
	"unicode/utf8"
)

// Engine and fusion identifiers for collection specifications.
const (
	BM25        = "bm25"
	Fields      = "fields"
	RRF         = "rrf"
	WeightedRRF = "weighted-rrf"
	Sum         = "sum"
	Max         = "max"
)

// Collection defines the named engines and plans of one publication.
// Every engine must be used and a plan named "default" is required.
type Collection struct {
	// Equality lists public metadata keys for exact matching before ranking.
	Equality []string          `json:"equality,omitempty"`
	Engines  map[string]Engine `json:"engines"`
	Plans    map[string]Plan   `json:"plans"`
}

// Engine scores full documents ("bm25") or weighted fields ("fields").
type Engine struct {
	Type   string  `json:"type"`
	Fields []Field `json:"fields,omitempty"`
}

// Field scores the original "title", "body" or "custom" public text.
// For custom fields, Text must contain every document ID, even for empty values.
type Field struct {
	Name   string            `json:"name"`
	Weight float64           `json:"weight"`
	Source string            `json:"source"`
	Text   map[string]string `json:"text,omitempty"`
}

// Plan selects one engine or combines multiple engines in order.
// Use "rrf" without weights or "weighted-rrf", "sum" or "max"
// with one positive weight per engine.
type Plan struct {
	Engines []string  `json:"engines"`
	Fusion  string    `json:"fusion,omitempty"`
	Weights []float64 `json:"weights,omitempty"`
}

// BuildCollection writes shared cards, optional passages and the selected scoring
// indexes to a fresh destination. The last object is the returned v2 manifest,
// suitable for assets.FromManifests. Discard partial output on error.
func BuildCollection(docs []Doc, dst Writer, opts BuildOptions, collection Collection) (*Manifest, error) {
	return buildCollection(docs, dst, opts, collection, nil)
}

// CompactOptions configures compact v3 metadata placement and independent engine scoring.
type CompactOptions struct {
	// InlineBytes is the per-column JSON threshold. Zero selects 64 KiB.
	InlineBytes uint32 `json:"inline_bytes"`
	// Scoring overrides the publication BM25 settings by logical engine name.
	Scoring map[string]Params `json:"scoring,omitempty"`
}

// BuildCompact publishes a compact v3 collection. Use compatible readers and browser assets.
// The same collection and options can be passed to BuildCollection for v2.
func BuildCompact(docs []Doc, dst Writer, opts BuildOptions, collection Collection, compact CompactOptions) (*Manifest, error) {
	raw, err := json.Marshal(struct {
		CompactOptions
		Passages bool `json:"passages"`
	}{compact, opts.Passages})
	if err != nil {
		return nil, fmt.Errorf("%w: %v", ErrInvalid, err)
	}
	return buildCollection(docs, dst, opts, collection, raw)
}

func buildCollection(docs []Doc, dst Writer, opts BuildOptions, collection Collection, compact json.RawMessage) (*Manifest, error) {
	if opts.Analyser != nil {
		return nil, fmt.Errorf("%w: custom analysers cannot be published", ErrInvalid)
	}
	// JSON would silently replace invalid bytes, changing equality semantics.
	if len(collection.Equality) > 0 {
		for _, d := range docs {
			for k, v := range d.Meta {
				if !utf8.ValidString(k) || !utf8.ValidString(v) {
					return nil, fmt.Errorf("%w: metadata must be UTF-8", ErrInvalid)
				}
			}
		}
	}
	// The native request still uses the original collection vocabulary.
	wire := Collection{Equality: collection.Equality, Engines: make(map[string]Engine), Plans: make(map[string]Plan)}
	for name, plan := range collection.Plans {
		switch plan.Fusion {
		case RRF, WeightedRRF, Sum, Max:
			plan.Fusion += "-v1"
		}
		wire.Plans[name] = plan
	}
	for name, engine := range collection.Engines {
		switch engine.Type {
		case BM25, Fields:
			engine.Type += "-v1"
		}
		wire.Engines[name] = engine
		if engine.Type == "bm25-v1" && len(engine.Fields) != 0 {
			return nil, fmt.Errorf("%w: BM25 uses full documents", ErrInvalid)
		}
		for _, field := range engine.Fields {
			if field.Source != "custom" && field.Text != nil {
				return nil, fmt.Errorf("%w: only custom fields accept text", ErrInvalid)
			}
			for id := range field.Text {
				if !utf8.ValidString(id) {
					return nil, fmt.Errorf("%w: field document ID must be UTF-8", ErrInvalid)
				}
			}
		}
	}
	spec, err := json.Marshal(wire)
	if err != nil {
		return nil, fmt.Errorf("%w: %v", ErrInvalid, err)
	}
	return publish(docs, dst, opts.withDefaults(), nil, publicationSpec{spec, compact})
}
