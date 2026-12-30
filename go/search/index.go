// Adapted from Colophon search (Apache-2.0). Modified for Indicis.
package search

import (
	"encoding/json"
	"fmt"
	"sort"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// Doc supplies indexable public text. Keep its ID stable across publications.
type Doc struct {
	ID    string
	URL   string
	Title string
	Body  string            // already-extracted plain text
	Meta  map[string]string // shown on the result card, indexed only for selected equality fields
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
	switch o.AnalyserID {
	case "", "simple":
		o.AnalyserID = SimpleAnalyserID
	case "identifier":
		o.AnalyserID = IdentifierID
	case "unicode":
		o.AnalyserID = Simple2ID
	case "unicode-full":
		o.AnalyserID = Simple2FullID
	}
	if o.BM25 == (Params{}) {
		o.BM25 = DefaultParams()
	}
	if o.ManifestName == "" {
		o.ManifestName = "manifest.json"
	}
	return o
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

// Index holds a shared immutable Rust reader. Encoded objects are kept for Emit.
type Index struct {
	reader *native.Reader
	name   string
	count  int
	custom Analyser
	files  objects
}

type objects map[string][]byte

func (o objects) Put(name string, data []byte) error { o[name] = data; return nil }

// Build streams content-addressed files from Rust to dst, manifest last.
func Build(docs []Doc, dst Writer, opts BuildOptions) (*Manifest, error) {
	if opts.Analyser != nil {
		return nil, fmt.Errorf("%w: custom analysers cannot be published", ErrInvalid)
	}
	return publish(docs, dst, opts.withDefaults(), nil, publicationSpec{})
}

type publicationSpec struct{ collection, compact json.RawMessage }

func validateDocument(d Doc, opts BuildOptions) error {
	if !utf8.ValidString(d.ID) {
		return fmt.Errorf("%w: document ID must be UTF-8", ErrInvalid)
	}
	if opts.Passages && !opts.SkipOversizedPassages && len(d.Body) > 1<<20 {
		return fmt.Errorf("%w: passage input exceeds 1 MiB", ErrLimit)
	}
	return nil
}

func (m *Manifest) capture(manifest string, dst Writer) func(string, []byte) error {
	return func(name string, data []byte) error {
		if name == manifest {
			if err := json.Unmarshal(data, m); err != nil {
				return err
			}
		}
		return dst.Put(name, data)
	}
}

func nativePublication(docs []Doc, opts BuildOptions, tokens map[string][]string) (native.Publication, error) {
	rows := make([]native.Document, len(docs))
	for i, d := range docs {
		if err := validateDocument(d, opts); err != nil {
			return native.Publication{}, err
		}
		rows[i] = native.Document(d)
	}
	return native.Publication{
		Docs: rows, Profile: opts.AnalyserID, Manifest: opts.ManifestName,
		K1: opts.BM25.K1, B: opts.BM25.B, Fuzzy: opts.Fuzzy,
		Passages: opts.Passages, AllowLarge: true, Tokens: tokens,
	}, nil
}

func publish(docs []Doc, dst Writer, opts BuildOptions, tokens map[string][]string, spec publicationSpec) (*Manifest, error) {
	request, err := nativePublication(docs, opts, tokens)
	if err != nil {
		return nil, err
	}
	var m Manifest
	put := m.capture(opts.ManifestName, dst)
	if spec.collection == nil {
		err = native.Publish(request, put)
	} else {
		err = native.PublishCollection(request, spec.collection, spec.compact, put)
	}
	if err != nil {
		return nil, err
	}
	return &m, nil
}

// NewIndex builds a private immutable index. A custom analyser remains a Go
// callback. Only its tokens cross the ABI, never a function pointer.
func NewIndex(docs []Doc, opts BuildOptions) (*Index, error) {
	custom := opts.Analyser
	var tokens map[string][]string
	if custom != nil {
		if opts.AnalyserID != "" {
			return nil, fmt.Errorf("%w: choose one analyser", ErrInvalid)
		}
		tokens = make(map[string][]string, len(docs))
		for _, d := range docs {
			if !utf8.ValidString(d.ID) {
				return nil, ErrInvalid
			}
			tokens[d.ID] = append([]string{}, custom(d.Title+" "+d.Body)...)
		}
	}
	opts = opts.withDefaults()
	files := objects{}
	if _, err := publish(docs, files, opts, tokens, publicationSpec{}); err != nil {
		return nil, err
	}
	reader, err := openReader(opts.ManifestName, Eager, files, nil)
	if err != nil {
		return nil, err
	}
	reader.base.custom = custom
	return reader.base, nil
}

// Close releases the Rust snapshot shared by all copies. It is safe to repeat.
func (ix *Index) Close() {
	if ix != nil && ix.reader != nil {
		ix.reader.Close()
	}
}

// Len returns the document count.
func (ix *Index) Len() int { return ix.count }

// Emit replays immutable objects before publishing the manifest.
func (ix *Index) Emit(dst Writer) (*Manifest, error) {
	if ix.reader.Closed() {
		return nil, ErrClosed
	}
	if ix.custom != nil {
		return nil, fmt.Errorf("%w: custom analysers cannot be published", ErrInvalid)
	}
	names := make([]string, 0, len(ix.files))
	for name := range ix.files {
		if name != ix.name {
			names = append(names, name)
		}
	}
	sort.Strings(names)
	for _, name := range append(names, ix.name) {
		if err := dst.Put(name, append([]byte(nil), ix.files[name]...)); err != nil {
			return nil, err
		}
	}
	var m Manifest
	if err := json.Unmarshal(ix.files[ix.name], &m); err != nil {
		return nil, err
	}
	return &m, nil
}

// Search returns the highest-ranked hits, or nil on failure. Non-positive
// limits return all hits. A successful miss returns a non-nil empty slice.
// Use SearchChecked to identify the error, including ErrLimit.
func (ix *Index) Search(query string, limit int) []Result {
	hits, _ := ix.SearchChecked(query, limit)
	return hits
}

// SearchChecked reports search failures, including [ErrLimit].
func (ix *Index) SearchChecked(query string, limit int) ([]Result, error) {
	return (&Reader{base: ix}).Search(query, limit)
}
