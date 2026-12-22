// Command matrix measures the public Go API on the paired runner's fixtures.
package main

import (
	"context"
	"encoding/json"
	"os"
	"strconv"
	"time"

	search "github.com/jmylchreest/indicis/go"
)

type scenario struct {
	Weights   map[string]any
	Options   search.ResidentOptions
	Selection search.Selection
	Queries   []search.Query
	Samples   int
	Durable   bool
}

func check(err error) {
	if err != nil {
		panic(err)
	}
}

func page(r search.Result) []any {
	hits := make([]any, 0, len(r.Hits))
	for _, h := range r.Hits {
		hits = append(hits, []any{h.Namespace, h.ID, h.Frequency, h.Score})
	}
	return []any{r.Total, r.Unique, hits}
}

func measure(n int, query func() error) []int64 {
	times := make([]int64, n)
	for i := range times {
		start := time.Now()
		check(query())
		times[i] = time.Since(start).Nanoseconds()
	}
	return times
}

func durable(ctx context.Context, c scenario, rows []search.Record) map[string]any {
	dir, err := os.MkdirTemp("", "matrix-")
	check(err)
	defer os.RemoveAll(dir)
	start := time.Now()
	db, err := (search.NativeClient{Weights: c.Weights}).CreateDatabase(ctx, dir)
	check(err)
	defer db.Close()
	stat, err := db.Commit(ctx, 1, search.Changes{Records: rows})
	check(err)
	build := time.Since(start).Nanoseconds()
	edits := make([]int64, c.Samples)
	for i := range edits {
		change := search.Changes{Records: []search.Record{{Namespace: "mutable", ID: strconv.Itoa(i), Text: "updated"}}}
		start = time.Now()
		stat, err = db.Commit(ctx, stat.Generation, change)
		check(err)
		edits[i] = time.Since(start).Nanoseconds()
	}
	start = time.Now()
	_, err = db.Compact(ctx, search.CompactionBudget{Buckets: 4, Bytes: 8 << 20, Force: true})
	check(err)
	compact := time.Since(start).Nanoseconds()
	db.Close()
	start = time.Now()
	next, err := search.OpenDatabase(ctx, dir)
	check(err)
	defer next.Close()
	reopen := time.Since(start).Nanoseconds()
	q := c.Queries[0]
	result, _, err := next.Search(ctx, q)
	check(err)
	times := measure(c.Samples, func() error { _, _, e := next.Search(ctx, q); return e })
	files, err := os.ReadDir(dir)
	check(err)
	var bytes int64
	for _, f := range files {
		info, e := f.Info()
		check(e)
		bytes += info.Size()
	}
	return map[string]any{"build": build, "bytes": bytes, "edits": edits, "compact": compact, "reopen": reopen, "results": []any{map[string]any{"page": page(result), "times": times}}}
}

func resident(ctx context.Context, c scenario, rows []search.Record) map[string]any {
	start := time.Now()
	r, _, err := (search.NativeClient{Weights: c.Weights}).OpenChunked(ctx, rows, search.BinaryV1)
	check(err)
	defer r.Close()
	check(r.Configure(ctx, c.Options))
	build := time.Since(start).Nanoseconds()
	var results []any
	var bytes uint64
	for _, q := range c.Queries {
		result, stats, e := r.SearchWith(ctx, q, c.Selection, true)
		check(e)
		bytes = stats.IndexBytes
		times := measure(c.Samples, func() error { _, _, e := r.SearchWith(ctx, q, c.Selection, false); return e })
		results = append(results, map[string]any{"page": page(result), "times": times, "engines": stats.Engines, "visited": stats.RowsVisited})
	}
	return map[string]any{"build": build, "bytes": bytes, "results": results}
}

func main() {
	var c scenario
	check(json.NewDecoder(os.Stdin).Decode(&c))
	var rows []search.Record
	f, e := os.Open(os.Args[1])
	check(e)
	check(json.NewDecoder(f).Decode(&rows))
	check(f.Close())
	run := resident
	if c.Durable {
		run = durable
	}
	check(json.NewEncoder(os.Stdout).Encode(run(context.Background(), c, rows)))
}
