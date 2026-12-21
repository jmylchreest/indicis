package dictionary

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"slices"
	"strings"

	"github.com/blevesearch/vellum"
	iradix "github.com/hashicorp/go-immutable-radix/v2"
	"golang.org/x/text/cases"
	"golang.org/x/text/unicode/norm"
)

func normalize(s string) string { return norm.NFC.String(cases.Fold().String(s)) }
func Vocabulary(words []string) []string {
	terms := make([]string, len(words))
	for i, w := range words {
		terms[i] = normalize(w)
	}
	slices.Sort(terms)
	return slices.Compact(terms)
}

var ErrLimit = errors.New("expansion limit")

const Normalization = "fold-nfc-1"
const MaxEdits = 2

// Capabilities lists benchmark implementations only. All accept the same
// expansion budget and return offsets into a shared postings table.
func Capabilities() []string { return []string{"sorted", "fst", "radix"} }

type Dictionary struct {
	terms []string
	fst   *vellum.FST
	image []byte
	radix *iradix.Tree[int]
}

// Build expects the sorted unique output of Vocabulary.
func Build(name string, terms []string) (*Dictionary, error) {
	switch name {
	case "sorted":
		return &Dictionary{terms: slices.Clone(terms)}, nil
	case "radix":
		tx := iradix.New[int]().Txn()
		for id, w := range terms {
			tx.Insert([]byte(w), id)
		}
		return &Dictionary{radix: tx.Commit()}, nil
	case "fst":
		var buf bytes.Buffer
		b, err := vellum.New(&buf, nil)
		if err != nil {
			return nil, err
		}
		for id, w := range terms {
			if err := b.Insert([]byte(w), uint64(id)); err != nil {
				return nil, err
			}
		}
		if err := b.Close(); err != nil {
			return nil, err
		}
		f, err := vellum.Load(buf.Bytes())
		if err != nil {
			return nil, err
		}
		return &Dictionary{fst: f, image: buf.Bytes()}, nil
	default:
		return nil, fmt.Errorf("unknown dictionary %q", name)
	}
}

func (d *Dictionary) walk(prefix string, visit func(string, int) bool) error {
	visitBytes := func(term []byte, id int) bool {
		if prefix != "" {
			return visit("", id)
		}
		return visit(string(term), id)
	}
	switch {
	case d.radix != nil:
		d.radix.Root().WalkPrefix([]byte(prefix), visitBytes)
	case d.fst != nil:
		// No valid UTF-8 suffix begins with 0xff.
		it, err := d.fst.Iterator([]byte(prefix), append([]byte(prefix), 0xff))
		if it != nil {
			defer it.Close()
		}
		for ; err == nil; err = it.Next() {
			term, id := it.Current()
			if visitBytes(term, int(id)) {
				return nil
			}
		}
		if err != vellum.ErrIteratorDone {
			return err
		}
	default:
		start, _ := slices.BinarySearch(d.terms, prefix)
		for i := start; i < len(d.terms) && strings.HasPrefix(d.terms[i], prefix); i++ {
			if visit(d.terms[i], i) {
				break
			}
		}
	}
	return nil
}

// Expand returns complete results in folded UTF-8 order or no results on
// error. Zero budget requests exhaustive expansion. Retry with zero only
// when the host can afford a full enumeration.
func (d *Dictionary) Expand(ctx context.Context, q string, k, limit int) ([]int, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if k < 0 || k > MaxEdits || limit < 0 {
		return nil, ErrLimit
	}
	q = normalize(q)
	prefix := q
	var needle []rune
	var row []int
	if k > 0 {
		// Even the first scalar can be edited. A literal seek could drop matches.
		prefix = ""
		needle = []rune(q)
		row = make([]int, len(needle)+1)
	}
	var out []int
	var stop error
	err := d.walk(prefix, func(term string, id int) bool {
		if stop = ctx.Err(); stop != nil {
			return true
		}
		if k > 0 && !fuzzy(needle, term, k, row) {
			return false
		}
		if limit > 0 && len(out) == limit {
			stop = ErrLimit
			return true
		}
		out = append(out, id)
		return false
	})
	if err != nil {
		return nil, err
	}
	if stop != nil {
		return nil, stop
	}
	return out, nil
}

// Reuse one Levenshtein row. Its minimum bounds every longer prefix.
func fuzzy(q []rune, term string, k int, row []int) bool {
	if len(q) <= k {
		return true
	}
	for i := range row {
		row[i] = i
	}
	for _, c := range term {
		diag := row[0]
		row[0]++
		best := row[0]
		for j, r := range q {
			cost := 0
			if c != r {
				cost++
			}
			old := row[j+1]
			row[j+1] = min(row[j]+1, old+1, diag+cost)
			diag = old
			best = min(best, row[j+1])
		}
		if row[len(q)] <= k {
			return true
		}
		if best > k {
			return false
		}
	}
	return false
}
