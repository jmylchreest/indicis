package search

import (
	"encoding/json"
	"io"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// BuildPaged publishes a v4 index from a stream ending in io.EOF.
// Use a private scratch directory, a writer accepting identical repeated
// objects and OpenLazy for queries. Passages expose the full public body.
func BuildPaged(next func() (Doc, error), scratch string, dst Writer, opts BuildOptions) error {
	if next == nil || dst == nil || scratch == "" || opts.Analyser != nil || opts.SkipOversizedPassages {
		return ErrInvalid
	}
	opts = opts.withDefaults()
	p := native.Publication{Docs: []native.Document{}, Profile: opts.AnalyserID, Manifest: opts.ManifestName, K1: opts.BM25.K1, B: opts.BM25.B, Fuzzy: opts.Fuzzy, Passages: opts.Passages}
	return native.PublishPaged(p, scratch, func(_ string) ([]byte, error) {
		d, err := next()
		if err == io.EOF {
			return []byte("null"), nil
		}
		if err != nil {
			return nil, err
		}
		if !utf8.ValidString(d.ID) {
			return nil, ErrInvalid
		}
		return json.Marshal(native.Document(d))
	}, dst.Put)
}
