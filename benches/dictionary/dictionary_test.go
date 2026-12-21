package dictionary

import (
	"context"
	"errors"
	"slices"
	"strings"
	"testing"
)

// Full matrix over all token prefixes, independent of rolling-row expansion.
func oracle(q, term string, k int) bool {
	if k == 0 {
		return strings.HasPrefix(term, q)
	}
	a, b := []rune(q), []rune(term)
	m := make([][]int, len(a)+1)
	for i := range m {
		m[i] = make([]int, len(b)+1)
		for j := range m[i] {
			if i == 0 || j == 0 {
				m[i][j] = i + j
				continue
			}
			cost := 0
			if a[i-1] != b[j-1] {
				cost = 1
			}
			m[i][j] = min(m[i-1][j]+1, m[i][j-1]+1, m[i-1][j-1]+cost)
		}
	}
	return slices.Min(m[len(a)]) <= k
}

func TestExpansion(t *testing.T) {
	ctx := context.Background()
	words := []string{"apple", "get", "getcontainingsymbol", "getter", "http", "httpclient", "ß", "café", "cafe\u0301", "συ", "東京", "🦀🦀"}
	terms := Vocabulary(words)
	if len(terms) != 11 || !slices.Contains(terms, "ss") || !slices.Contains(terms, "café") {
		t.Fatal(terms)
	}
	for _, name := range []string{"sorted", "fst", "radix"} {
		d, err := Build(name, terms)
		if err != nil {
			t.Fatal(err)
		}
		for _, raw := range []string{"", "G", "Get", "GetContainingSymbol", "GETTER", "HTTP", "Cafe\u0301", "CAFÉ", "Σ", "東", "🦀", "gter", "getttr", "gettetr", "xet", "z", "zzzz", "🦀🦀🦀"} {
			for k := 0; k <= 2; k++ {
				var want []int
				for id, word := range terms {
					if oracle(normalize(raw), word, k) {
						want = append(want, id)
					}
				}
				got, err := d.Expand(ctx, raw, k, 0)
				if err != nil || !slices.Equal(got, want) {
					t.Fatalf("%s %q k=%d got %v %v want %v", name, raw, k, got, err, want)
				}
				if len(want) > 1 {
					got, err = d.Expand(ctx, raw, k, len(want)-1)
					if !errors.Is(err, ErrLimit) || got != nil {
						t.Fatalf("partial %s %q %v %v", name, raw, got, err)
					}
				}
			}
		}
		cancelled, cancel := context.WithCancel(ctx)
		cancel()
		if got, err := d.Expand(cancelled, "", 0, 0); got != nil || !errors.Is(err, context.Canceled) {
			t.Fatal(got, err)
		}
	}
}

func TestBudgets(t *testing.T) {
	for _, name := range Capabilities() {
		d, err := Build(name, []string{"apple", "apricot"})
		if err != nil {
			t.Fatal(err)
		}
		got, err := d.Expand(context.Background(), "a", 0, 2)
		if err != nil || !slices.Equal(got, []int{0, 1}) {
			t.Fatal(name, got, err)
		}
		for _, pair := range [][2]int{{3, 0}, {-1, 0}, {0, -1}} {
			if got, err := d.Expand(context.Background(), "", pair[0], pair[1]); got != nil || !errors.Is(err, ErrLimit) {
				t.Fatal(name, got, err)
			}
		}
	}
}
