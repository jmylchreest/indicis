package dictionary

import (
	"bytes"
	"context"
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"io/fs"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/blevesearch/vellum"
)

// Each occurrence has one posting. Record order breaks ties within a term.
func corpus(t *testing.T, root string) ([]string, [][]string) {
	rows := map[string][]string{}
	add := func(name, path string) { term := normalize(name); rows[term] = append(rows[term], path) }
	if root == "" {
		for i := range 20000 {
			add(fmt.Sprintf("%s%05d", []string{"Get", "Set", "Parse", "New", "Read", "Write", "List", "Load"}[i%8], i), "synthetic")
		}
		add(target, source)
	} else {
		err := filepath.WalkDir(root, func(path string, d fs.DirEntry, err error) error {
			if err != nil {
				return err
			}
			if d.IsDir() && (d.Name() == "vendor" || strings.HasPrefix(d.Name(), ".")) {
				return filepath.SkipDir
			}
			if !strings.HasSuffix(path, ".go") || strings.HasSuffix(path, "_test.go") {
				return nil
			}
			f, err := parser.ParseFile(token.NewFileSet(), path, nil, parser.SkipObjectResolution)
			if err != nil {
				return err
			}
			rel, err := filepath.Rel(root, path)
			if err != nil {
				return err
			}
			for _, decl := range f.Decls {
				if fn, ok := decl.(*ast.FuncDecl); ok {
					add(fn.Name.Name, filepath.ToSlash(rel))
				}
			}
			return nil
		})
		if err != nil {
			t.Fatal(err)
		}
	}
	var terms []string
	for term := range rows {
		terms = append(terms, term)
	}
	slices.Sort(terms)
	postings := make([][]string, len(terms))
	for id, term := range terms {
		postings[id] = rows[term]
	}
	return terms, postings
}

const target = "GetContainingSymbol"
const source = "pkg/store/code.go"

func median(n int, f func()) time.Duration {
	samples := make([]time.Duration, n)
	for i := range samples {
		start := time.Now()
		f()
		samples[i] = time.Since(start)
	}
	slices.Sort(samples)
	return samples[n/2]
}

func retained(t *testing.T, start func() *Dictionary, terms int) float64 {
	copies := make([]*Dictionary, 10)
	var before, after runtime.MemStats
	runtime.GC()
	runtime.ReadMemStats(&before)
	for i := range copies {
		copies[i] = start()
	}
	runtime.GC()
	runtime.ReadMemStats(&after)
	runtime.KeepAlive(copies)
	if after.HeapAlloc < before.HeapAlloc {
		t.Fatal("unstable heap baseline")
	}
	return float64(after.HeapAlloc-before.HeapAlloc) / float64(len(copies)*terms)
}

func TestMeasure(t *testing.T) {
	if os.Getenv("MEASURE") == "" {
		t.Skip("set MEASURE=1 for timing")
	}
	terms, postings := corpus(t, os.Getenv("AIDE_GO"))
	id, ok := slices.BinarySearch(terms, normalize(target))
	if !ok || !slices.Contains(postings[id], source) {
		t.Fatal("missing target definition")
	}
	delta := make([]string, max(1, len(terms)/100))
	for i := range delta {
		delta[i] = fmt.Sprintf("getdelta%05d", i)
	}
	t.Logf("%d terms + %d new", len(terms), len(delta))
	for _, name := range Capabilities() {
		build := func(words []string) *Dictionary {
			d, err := Build(name, words)
			if err != nil {
				t.Fatal(err)
			}
			return d
		}
		d := build(terms)
		data := d.image
		if data == nil {
			data = []byte(strings.Join(terms, "\n"))
		}
		start := func() *Dictionary {
			if name != "fst" {
				return build(strings.Split(string(data), "\n"))
			}
			f, err := vellum.Load(bytes.Clone(data))
			if err != nil {
				t.Fatal(err)
			}
			return &Dictionary{fst: f}
		}
		heap := retained(t, start, len(terms))
		cold := median(15, func() { runtime.KeepAlive(start()) })
		initial := median(15, func() { runtime.KeepAlive(build(terms)) })
		merge := median(15, func() {
			words := append(slices.Clone(terms), delta...)
			slices.Sort(words)
			runtime.KeepAlive(build(slices.Compact(words)))
		})
		t.Logf("%s heap=%.1f B/term start=%v build=%v merge=%v", name, heap, cold, initial, merge)
		expand := func(q string, k int) []int {
			ids, err := d.Expand(context.Background(), q, k, 0)
			if err != nil {
				t.Fatal(err)
			}
			return ids
		}
		typo := strings.Replace("GetContainingSymbol", "a", "", 1)
		for _, q := range []string{"G", "Get", target, typo} {
			k := 0
			if q == typo {
				k = 1
			}
			elapsed := median(101, func() { expand(q, k) })
			t.Logf("%s %s k=%d n=%d %v", name, q, k, len(expand(q, k)), elapsed)
		}
		rank := func(q string) int {
			n := 0
			for _, term := range expand(q, 0) {
				for _, path := range postings[term] {
					n++
					if term == id && path == source {
						return n
					}
				}
			}
			t.Fatal("target absent for", q)
			return 0
		}
		first, final := 0, 0
		for i := 1; i <= len(target); i++ {
			final = rank(target[:i])
			if first == 0 && final <= 10 {
				first = i
			}
		}
		if first == 0 {
			t.Fatal("no useful result")
		}
		useful := median(101, func() {
			for i := 1; i <= first; i++ {
				rank(target[:i])
			}
		})
		t.Logf("%s first=%s time=%v final rank=%d", name, target[:first], useful, final)
	}
}
