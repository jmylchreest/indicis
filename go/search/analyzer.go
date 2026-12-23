package search

import "github.com/jmylchreest/indicis/go/internal/native"

const (
	IdentifierID     = "identifier-1"
	SimpleAnalyserID = "simple-1"
	Simple2ID        = "simple-2"
	Simple2FullID    = "simple-2-full"
)

func builtin(id string) Analyser {
	switch id {
	case IdentifierID, SimpleAnalyserID, Simple2ID, Simple2FullID:
		return func(text string) []string {
			terms, err := native.Analyse(id, text)
			if err != nil {
				panic(err)
			}
			return terms
		}
	}
	return nil
}

// Analyse tokenises text with the Rust simple-1 analyser. It panics if the
// binding fails. Use AnalyseChecked to handle errors explicitly.
func Analyse(text string) []string { return builtin(SimpleAnalyserID)(text) }

// AnalyseChecked applies simple-1 and reports native binding errors.
func AnalyseChecked(text string) ([]string, error) { return native.Analyse(SimpleAnalyserID, text) }
