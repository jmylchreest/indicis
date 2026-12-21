// Compare two pure Go readers against one trusted publication. See ../README.md.
package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"slices"
	"time"

	reference "github.com/jmylchreest/colophon/search"
	current "github.com/jmylchreest/indicis/go/search"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}

func pair(label string, trials int, old, next func()) {
	var elapsed [2][]time.Duration
	for i := 0; i <= trials; i++ {
		for _, j := range []int{i % 2, 1 - i%2} {
			call := [2]func(){old, next}[j]
			start := time.Now()
			call()
			duration := time.Since(start)
			if i != 0 {
				elapsed[j] = append(elapsed[j], duration)
			}
		}
	}
	for _, series := range elapsed {
		slices.Sort(series)
	}
	fmt.Println(label, elapsed[0][trials/2], elapsed[1][trials/2])
}

func main() {
	if len(os.Args) != 2 {
		panic("expected a static publication directory")
	}
	fsys := os.DirFS(os.Args[1])
	var old *reference.Index
	var next *current.Index
	var err error
	pair("open", 11, func() { old, err = reference.Open(fsys); check(err) }, func() { next, err = current.Open(fsys); check(err) })
	for _, q := range []string{"search", "searhc", "site search", "absentxyz"} {
		a, e := json.Marshal(old.Search(q, 10))
		check(e)
		b, e := json.Marshal(next.Search(q, 10))
		check(e)
		if !bytes.Equal(a, b) {
			panic("result mismatch: " + q)
		}
		pair(q, 151, func() { old.Search(q, 10) }, func() { next.Search(q, 10) })
	}
}
