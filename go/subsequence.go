package indicis

import "strings"

// MayMatch is a conservative pure Go prefilter for host-owned records.
// Recheck candidates with the selected scorer, especially non-ASCII inputs.
func (q CandidateQuery) MayMatch(text string) bool {
	if !q.subsequence {
		return strings.HasPrefix(text, q.text)
	}
	if !asciiOnly(text) || !asciiOnly(q.text) {
		return true
	}
	j := 0
	for i := 0; i < len(text) && j < len(q.text); i++ {
		if lowerASCII(text[i]) == lowerASCII(q.text[j]) {
			j++
		}
	}
	return j == len(q.text)
}
func asciiOnly(s string) bool {
	for i := 0; i < len(s); i++ {
		if s[i] >= 128 {
			return false
		}
	}
	return true
}
func lowerASCII(c byte) byte {
	if c >= 'A' && c <= 'Z' {
		return c + ('a' - 'A')
	}
	return c
}
