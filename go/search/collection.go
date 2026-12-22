// SPDX-License-Identifier: MIT
package search

import (
	"encoding/json"
	"fmt"
	"unicode/utf8"
)

// Collection defines the named engines and plans of one experimental v2 publication.
// Every engine must be used and a plan named "default" is required.
type Collection struct {
	Engines map[string]Engine `json:"engines"`
	Plans   map[string]Plan   `json:"plans"`
}

// Engine scores full documents ("bm25-v1") or weighted fields ("fields-v1").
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
// Use "rrf-v1" without weights or "weighted-rrf-v1", "sum-v1" or "max-v1"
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
	if opts.Analyser != nil {
		return nil, fmt.Errorf("%w: custom analysers cannot be published", ErrInvalid)
	}
	for _, engine := range collection.Engines {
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
	spec, err := json.Marshal(collection)
	if err != nil {
		return nil, fmt.Errorf("%w: %v", ErrInvalid, err)
	}
	return publish(docs, dst, opts.withDefaults(), nil, spec)
}
