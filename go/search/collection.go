// SPDX-License-Identifier: MIT
package search

import (
	"encoding/json"
	"fmt"
	"slices"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// Engine and fusion identifiers for collection specifications.
const (
	BM25   = "bm25"
	Fields = "fields"
	// BM25F combines the weighted frequencies for each term across fields
	// before saturation. Available with compact and paged collections.
	BM25F       = "bm25f"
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

// Engine scores full documents (BM25) or weighted fields (Fields or BM25F).
type Engine struct {
	Type   string  `json:"type"`
	Fields []Field `json:"fields,omitempty"`
}

// Field scores the original "title", "body" or "custom" public text.
// For custom fields, Text must contain every document ID, even for empty values.
// BuildPagedCollection takes values from PagedDocument.Fields instead.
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
// Use BuildCollection for v2 when the collection does not require BM25F or per-engine scoring.
func BuildCompact(docs []Doc, dst Writer, opts BuildOptions, collection Collection, compact CompactOptions) (*Manifest, error) {
	return buildCollection(docs, dst, opts, collection, &compact)
}

// QueryCompact builds a private compact snapshot and runs a named plan in a
// single native call. Use "default" for the default plan. A non-positive limit
// returns all hits. The snapshot is discarded on return, including on error.
// For multiple queries, build once with BuildCompact and reuse a Reader.
func QueryCompact(docs []Doc, opts BuildOptions, collection Collection, compact CompactOptions, query string, limit int, plan string) ([]Result, error) {
	if err := validateQuery(query); err != nil {
		return nil, err
	}
	spec, err := collectionSpec(docs, opts, collection, &compact)
	if err != nil {
		return nil, err
	}
	request, err := nativePublication(docs, opts.withDefaults(), nil)
	if err != nil {
		return nil, err
	}
	return results(native.QueryCompact[Result](request, spec.collection, spec.compact, query, limit, plan))
}

func buildCollection(docs []Doc, dst Writer, opts BuildOptions, collection Collection, compact *CompactOptions) (*Manifest, error) {
	spec, err := collectionSpec(docs, opts, collection, compact)
	if err != nil {
		return nil, err
	}
	return publish(docs, dst, opts.withDefaults(), nil, spec)
}

func collectionSpec(docs []Doc, opts BuildOptions, collection Collection, compact *CompactOptions) (publicationSpec, error) {
	if opts.Analyser != nil {
		return publicationSpec{}, fmt.Errorf("%w: custom analysers cannot be published", ErrInvalid)
	}
	// JSON would silently replace invalid bytes, changing equality semantics.
	if len(collection.Equality) > 0 {
		for _, d := range docs {
			for k, v := range d.Meta {
				if !utf8.ValidString(k) || !utf8.ValidString(v) {
					return publicationSpec{}, fmt.Errorf("%w: metadata must be UTF-8", ErrInvalid)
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
		case BM25F:
			if compact == nil {
				return publicationSpec{}, fmt.Errorf("%w: BM25F requires a compact or paged collection", ErrInvalid)
			}
			engine.Type = "fields-v1"
		case BM25, Fields:
			engine.Type += "-v1"
		}
		wire.Engines[name] = engine
		if engine.Type == "bm25-v1" && len(engine.Fields) != 0 {
			return publicationSpec{}, fmt.Errorf("%w: BM25 uses full documents", ErrInvalid)
		}
		for _, field := range engine.Fields {
			if field.Source != "custom" && field.Text != nil {
				return publicationSpec{}, fmt.Errorf("%w: only custom fields accept text", ErrInvalid)
			}
			for id := range field.Text {
				if !utf8.ValidString(id) {
					return publicationSpec{}, fmt.Errorf("%w: field document ID must be UTF-8", ErrInvalid)
				}
			}
		}
	}
	spec, err := json.Marshal(wire)
	if err != nil {
		return publicationSpec{}, fmt.Errorf("%w: %v", ErrInvalid, err)
	}
	var raw json.RawMessage
	if compact != nil {
		raw, err = compactConfig(opts, collection, *compact)
		if err != nil {
			return publicationSpec{}, err
		}
	}
	return publicationSpec{spec, raw}, nil
}

func compactConfig(opts BuildOptions, collection Collection, compact CompactOptions) (json.RawMessage, error) {
	var names []string
	for name, engine := range collection.Engines {
		if engine.Type == BM25F {
			names = append(names, name)
		}
	}
	slices.Sort(names)
	raw, err := json.Marshal(struct {
		CompactOptions
		Passages bool     `json:"passages"`
		BM25F    []string `json:"bm25f,omitempty"`
	}{compact, opts.Passages, names})
	if err != nil {
		return nil, fmt.Errorf("%w: %v", ErrInvalid, err)
	}
	return raw, nil
}
