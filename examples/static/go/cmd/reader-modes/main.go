// Command reader-modes measures the same publications as the Rust reader_modes example.
package main

import (
	"encoding/json"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/jmylchreest/indicis/go/search"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}

func main() {
	root := os.DirFS(os.Args[1])
	mode, ok := map[string]search.OpenMode{"lazy": search.Lazy, "eager": search.Eager}[os.Args[2]]
	limit, budgeted := strings.CutPrefix(os.Args[2], "budget-")
	open := search.OpenBudgeted
	if strings.HasPrefix(os.Args[2], "auto-") {
		limit, budgeted = strings.CutPrefix(os.Args[2], "auto-")
		open = search.OpenAuto
	}
	var budget uint64
	if budgeted {
		n, err := strconv.ParseUint(limit, 10, 64)
		check(err)
		budget = n
	} else if !ok {
		panic("unknown open mode")
	}
	samples, err := strconv.Atoi(os.Args[3])
	check(err)
	var queries []string
	check(json.NewDecoder(os.Stdin).Decode(&queries))
	out := json.NewEncoder(os.Stdout)
	for range samples {
		start := time.Now()
		var reader *search.Reader
		if budgeted {
			reader, err = open(root, "manifest.json", budget)
		} else {
			reader, err = search.OpenWithMode(root, "manifest.json", mode)
		}
		elapsed := time.Since(start)
		check(err)
		times := make([]time.Duration, len(queries))
		pages := make([][][4]any, len(queries))
		for i, q := range queries {
			now := time.Now()
			hits, err := reader.Query(q, 10, "default")
			times[i] = time.Since(now)
			check(err)
			pages[i] = make([][4]any, len(hits))
			for j, h := range hits {
				pages[i][j] = [4]any{h.ID, h.Score, h.Title, h.URL}
			}
		}
		var cache any
		if budgeted {
			cache, err = reader.CacheStats()
			check(err)
		}
		reader.Close()
		check(out.Encode(map[string]any{"open": elapsed, "times": times, "pages": pages, "cache": cache}))
	}
}
