// Adapted from Colophon search (Apache-2.0). Modified for Indicis.
package search

import (
	"fmt"
	"math"
	"sort"
	"strings"
	"sync"
)

// Doc is anything indexable. The engine knows nothing about colophon pages — a caller maps its
// own content onto this. ID must be stable across builds (colophon uses the page URL): postings
// are keyed by an integer interned from the sorted IDs, so a stable ID keeps an unrelated doc's
// postings byte-identical when the set changes (see the static search specification, Determinism).
type Doc struct {
	ID    string
	URL   string
	Title string
	Body  string            // already-extracted plain text
	Meta  map[string]string // shown on the result card; not indexed
}

// Params are the BM25 tuning constants. The JSON tags are the wire form the browser reader keys
// on (m.bm25.k1 / m.bm25.b).
type Params struct {
	K1 float64 `json:"k1"` // term-frequency saturation
	B  float64 `json:"b"`  // length normalisation
}

// DefaultParams are the conventional BM25 defaults.
func DefaultParams() Params { return Params{K1: 1.2, B: 0.75} }

// Analyser turns text into terms. The same Analyser must build and query an index — see Analyse.
type Analyser func(string) []string

// BuildOptions configure index construction. The zero value is valid (simple analyser, default
// BM25, "manifest.json").
type BuildOptions struct {
	// AnalyserID selects a built-in tokeniser. Empty means simple-1.
	AnalyserID string
	// Analyser overrides tokenisation for in-memory searches only. Leave nil for v1 publication.
	Analyser Analyser
	BM25     Params
	// ManifestName is the emitted manifest filename. Defaults to "manifest.json". A caller that
	// publishes several builds (environments) to one bucket gives each a distinct name so their
	// mutable roots don't collide — shards/fragments are content-addressed and safely shared.
	ManifestName string
	// Fuzzy enables typo-tolerant matching: the build emits a trigram index, and Search falls
	// back to trigram + bounded-Levenshtein candidates when a token has no exact/prefix match.
	Fuzzy bool
	// Passages publishes the rest of long bodies for query-aware snippets.
	// Enable only when every document is public.
	Passages bool
	// SkipOversizedPassages keeps the preview and full ranking input for
	// bodies over 1 MiB instead of rejecting the build. Ignored unless Passages is enabled.
	SkipOversizedPassages bool
}

func (o BuildOptions) withDefaults() BuildOptions {
	if o.AnalyserID == "" {
		o.AnalyserID = SimpleAnalyserID
	}
	if o.Analyser == nil {
		o.Analyser = builtin(o.AnalyserID)
	}
	if o.BM25 == (Params{}) {
		o.BM25 = DefaultParams()
	}
	if o.ManifestName == "" {
		o.ManifestName = "manifest.json"
	}
	return o
}

// posting records that a term occurs in a doc tf times.
type posting struct {
	doc int
	tf  int
}

type docMeta struct {
	passageBody string
	id          string
	url         string
	title       string
	excerpt     string
	text        string // capped plain body, for query-aware snippets + highlighting in the reader
	meta        map[string]string
}

// Index is an in-memory inverted index with BM25 statistics — the shared core behind both the
// CLI query surface and the static-index emitter. Title and Body are indexed as one field in v1
// (field weighting is future work).
type Index struct {
	params         Params
	analyser       Analyser
	customAnalyser bool
	analyserID     string
	manifestName   string
	fuzzy          bool
	docs           []docMeta // interned int id → metadata
	docLen         []int     // interned int id → token count
	avgdl          float64
	post           map[string][]posting // term → postings, sorted by doc
	vocabulary     []string
	trigramIndex   func() map[string][]string // trigram → terms, built lazily for fuzzy lookup
}

// NewIndex builds an in-memory index from docs. Integer doc ids are interned by sorted stable
// ID, so the assignment is deterministic. It errors on an empty or duplicate ID.
func NewIndex(docs []Doc, opts BuildOptions) (*Index, error) {
	custom := opts.Analyser != nil
	if custom && opts.AnalyserID != "" {
		return nil, fmt.Errorf("search: choose a custom analyser or a built-in ID")
	}
	opts = opts.withDefaults()
	if opts.Analyser == nil {
		return nil, fmt.Errorf("search: unknown analyser %q", opts.AnalyserID)
	}

	sorted := append([]Doc(nil), docs...)
	sort.Slice(sorted, func(i, j int) bool { return sorted[i].ID < sorted[j].ID })

	ix := &Index{customAnalyser: custom, analyserID: opts.AnalyserID, params: opts.BM25, analyser: opts.Analyser, manifestName: opts.ManifestName, fuzzy: opts.Fuzzy, post: map[string][]posting{}}
	var totalLen int
	for n, d := range sorted {
		if d.ID == "" {
			return nil, fmt.Errorf("search: document at position %d has an empty ID", n)
		}
		if n > 0 && sorted[n-1].ID == d.ID {
			return nil, fmt.Errorf("search: duplicate document ID %q", d.ID)
		}
		ix.docs = append(ix.docs, docMeta{
			id: d.ID, url: d.URL, title: d.Title,
			excerpt: makeExcerpt(d.Body, excerptRunes),
			text:    capText(d.Body, snippetTextCap),
			meta:    d.Meta,
		})

		if opts.Passages && len(d.Body) > snippetTextCap {
			if len(d.Body) <= 1<<20 {
				ix.docs[n].passageBody = d.Body
			} else if !opts.SkipOversizedPassages {
				return nil, fmt.Errorf("search: passage input exceeds 1 MiB")
			}
		}
		tokens := opts.Analyser(d.Title + " " + d.Body)
		ix.docLen = append(ix.docLen, len(tokens))
		totalLen += len(tokens)

		freq := map[string]int{}
		for _, t := range tokens {
			freq[t]++
		}
		// n increases monotonically, so each term's postings stay sorted by doc.
		for term, f := range freq {
			ix.post[term] = append(ix.post[term], posting{doc: n, tf: f})
		}
	}
	if len(ix.docs) > 0 {
		ix.avgdl = float64(totalLen) / float64(len(ix.docs))
	}
	ix.prepare()
	return ix, nil
}

// Both constructors finish the immutable vocabulary before exposing the index.
// Defer the larger trigram map until a typo actually needs it.
func (ix *Index) prepare() {
	terms := make([]string, 0, len(ix.post))
	for term := range ix.post {
		terms = append(terms, term)
	}
	sort.Strings(terms)
	ix.vocabulary = terms
	if ix.fuzzy {
		ix.trigramIndex = sync.OnceValue(func() map[string][]string {
			table := make(map[string][]string)
			for _, term := range terms {
				for _, g := range trigrams(term) {
					table[g] = append(table[g], term)
				}
			}
			return table
		})
	}
}

// Len reports the number of indexed documents.
func (ix *Index) Len() int { return len(ix.docs) }

// fuzzyCandidates returns the index terms within the edit-distance budget of qt, gathered from
// the trigram index — the same candidate set the JS reader derives from the emitted trigram
// shards, so fuzzy results match across Go and JS.
func (ix *Index) fuzzyCandidates(qt string) []string {
	index := ix.trigramIndex()
	cand := map[string]struct{}{}
	for _, g := range trigrams(qt) {
		for _, term := range index[g] {
			cand[term] = struct{}{}
		}
	}
	budget := maxEditDist(qt)
	var out []string
	for term := range cand {
		if prefixLevenshtein(qt, term) <= budget {
			out = append(out, term)
		}
	}
	return out
}

// Result is one ranked hit. Text is the capped plain body (for query-aware snippets/highlighting);
// Excerpt is a fixed leading snippet for cheap display.
type Result struct {
	ID      string
	URL     string
	Title   string
	Excerpt string
	Text    string
	Score   float64
	Meta    map[string]string
}

// Search ranks documents against the query with BM25 and returns the top limit (all, if limit <=
// 0). Matching is by prefix: each analysed query term matches every index term that begins with
// it (so "wiki" finds "wikilinks", and an exact term is just the length-N prefix). The union of
// matched index terms is scored once each, in sorted order, so the result is deterministic and
// matches the JS reader within the format’s score tolerance. Ties break on doc ID.
func (ix *Index) Search(query string, limit int) []Result {
	matched := map[string]struct{}{}
	for _, qt := range ix.analyser(query) {
		hit := false
		start := sort.SearchStrings(ix.vocabulary, qt)
		for _, term := range ix.vocabulary[start:] {
			if !strings.HasPrefix(term, qt) {
				break
			}
			matched[term] = struct{}{}
			hit = true
		}
		// Fuzzy fallback: only when a token has no exact/prefix match, so clean queries stay clean.
		if !hit && ix.fuzzy {
			for _, term := range ix.fuzzyCandidates(qt) {
				matched[term] = struct{}{}
			}
		}
	}
	return ix.score(matched, limit)
}

func (ix *Index) score(matched map[string]struct{}, limit int) []Result {
	n := float64(len(ix.docs))
	scores := map[int]float64{}
	terms := make([]string, 0, len(matched))
	for t := range matched {
		terms = append(terms, t)
	}
	sort.Strings(terms)

	for _, term := range terms {
		postings := ix.post[term]
		df := float64(len(postings))
		idf := math.Log(1 + (n-df+0.5)/(df+0.5))
		for _, p := range postings {
			dl := float64(ix.docLen[p.doc])
			tf := float64(p.tf)
			denom := tf + ix.params.K1*(1-ix.params.B+ix.params.B*dl/ix.avgdl)
			scores[p.doc] += idf * (tf * (ix.params.K1 + 1)) / denom
		}
	}

	results := make([]Result, 0, len(scores))
	for doc, score := range scores {
		m := ix.docs[doc]
		results = append(results, Result{
			ID: m.id, URL: m.url, Title: m.title, Excerpt: m.excerpt, Text: m.text, Score: score, Meta: m.meta,
		})
	}
	sort.Slice(results, func(i, j int) bool {
		if results[i].Score != results[j].Score {
			return results[i].Score > results[j].Score
		}
		return results[i].ID < results[j].ID
	})
	if limit > 0 && len(results) > limit {
		results = results[:limit]
	}
	return results
}
