// Adapted from Colophon search (Apache-2.0). Modified for Indicis.
package search

import (
	"strings"
	"unicode"
)

// SimpleAnalyserID identifies the v1 tokenisation rules. It is recorded in the emitted manifest
// so a browser reader can refuse an index built by incompatible rules. Bump it whenever the
// rules change (e.g. when NFC normalisation or stemming is added) — see the static search specification.
const SimpleAnalyserID = "simple-1"

// Analyse applies Unicode simple lowercase to each code point and splits on
// runs of non-letters and non-numbers. The shared testdata/analyzer.json vectors
// guard compatibility with the browser reader and existing simple-1 indexes.
func Analyse(text string) []string {
	lower := strings.ToLower(text)
	return strings.FieldsFunc(lower, isSeparator)
}

// isSeparator reports whether r breaks a token: anything that is not a letter or a number. This
// is the exact rule the JS reader mirrors with /[^\p{L}\p{N}]+/u.
func isSeparator(r rune) bool {
	return !unicode.IsLetter(r) && !unicode.IsNumber(r)
}
