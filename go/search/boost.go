package search

import "github.com/jmylchreest/indicis/go/internal/native"

// FieldBoost adds Weight extra occurrences of each analysed term to the
// postings and document length, without changing the displayed title or body.
// Weight must be between 1 and 32.
// Text must be public. Its terms are recoverable from a published index.
type FieldBoost struct {
	Text   string
	Weight int
}

// Use the binding's token override so all v1 readers score the same postings.
// Only documents with boosts need to cross the native boundary as tokens.
func boostedTokens(docs []Doc, opts BuildOptions) (map[string][]string, error) {
	out := make(map[string][]string)
	remaining := 4_000_000 // Same token budget as the Rust publisher.
	for _, d := range docs {
		fields, ok := opts.Boosts[d.ID]
		if !ok {
			continue
		}
		terms, err := native.Analyse(opts.AnalyserID, d.Title+" "+d.Body)
		if err != nil {
			return nil, err
		}
		remaining -= len(terms)
		if remaining < 0 {
			return nil, ErrLimit
		}
		for _, field := range fields {
			if field.Weight <= 0 || field.Weight > 32 {
				return nil, ErrInvalid
			}
			extra, err := native.Analyse(opts.AnalyserID, field.Text)
			if err != nil {
				return nil, err
			}
			if len(extra) > remaining/field.Weight {
				return nil, ErrLimit
			}
			remaining -= len(extra) * field.Weight
			for i := 0; i < field.Weight; i++ {
				terms = append(terms, extra...)
			}
		}
		if len(terms) == 0 {
			terms = []string{}
		}
		out[d.ID] = terms
	}
	if len(out) != len(opts.Boosts) {
		return nil, ErrInvalid
	}
	return out, nil
}
