// Command soak measures exact resident retrieval under concurrent replacement.
package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"os"
	"reflect"
	"runtime"
	"slices"
	"sync"
	"sync/atomic"
	"time"

	"github.com/jmylchreest/indicis/go"
)

type config struct {
	Rows, Collections, Readers, Requests, UpdateEvery, CheckEvery int
	Duration                                                      time.Duration
}
type report struct {
	Fixture                                                                     string
	Config                                                                      config
	ColdOpenNS, ElapsedNS, P50NS, P95NS, P99NS, NativeNS, TransportNS           int64
	Queries, Updates, Recoveries, ParityChecks, Stale, Fallbacks, Cancellations int
	IndexBytes, InputBytes, ReplacementBytes, GoAllocBytes                      uint64
	QueriesPerSec                                                               float64
}
type collection struct {
	sync.RWMutex
	view       *indicis.Resident
	generation int
}

func fixture(n, g int) []indicis.Record {
	rows := make([]indicis.Record, n)
	for i := range rows {
		rows[i] = indicis.Record{Namespace: "symbols", ID: fmt.Sprint(i), Text: fmt.Sprintf("lookup client%07d generation%07d", i, g)}
	}
	if g > 0 {
		rows[0].ID = fmt.Sprintf("renamed%d", g)
		rows[1].Text = "edited"
		rows = rows[:n-1]
	}
	return rows
}

func open(n, g int) (*indicis.Resident, uint64, uint64, error) {
	ctx := context.Background()
	v, stats, err := (indicis.NativeClient{}).OpenChunked(ctx, fixture(n, g), indicis.ChunkedJSON)
	if err != nil {
		return nil, 0, 0, err
	}
	if err = v.Configure(ctx, indicis.ResidentOptions{Engines: []indicis.Engine{indicis.Trigram}, Budget: 256 << 20}); err != nil {
		v.Close()
		return nil, 0, 0, err
	}
	d, err := v.Explain(ctx, indicis.Query{Text: "lookup"}, indicis.Selection{})
	if err != nil {
		v.Close()
		return nil, 0, 0, err
	}
	return v, stats.Bytes, d.IndexBytes, nil
}
func lookup(v *indicis.Resident, g, i int, check bool) (time.Duration, *indicis.Diagnostics, error) {
	ctx := context.Background()
	term := []string{"lo", "lookup", "absent", "client0000000"}[i%4]
	q := indicis.Query{Text: term, Limit: 20}
	start := time.Now()
	got, d, err := v.SearchWith(ctx, q, indicis.Selection{}, true)
	elapsed := time.Since(start)
	if err != nil {
		return 0, nil, err
	}
	if i%4 == 3 {
		id := "0"
		if g != 0 {
			id = fmt.Sprintf("renamed%d", g)
		}
		if len(got.Hits) != 1 || got.Hits[0].ID != id {
			return 0, nil, fmt.Errorf("stale ID at generation %d", g)
		}
	}
	if check {
		want, _, err := v.SearchWith(ctx, q, indicis.Selection{Engines: []indicis.Engine{indicis.Scan}}, false)
		if err != nil {
			return 0, nil, err
		}
		if !reflect.DeepEqual(got, want) {
			return 0, nil, fmt.Errorf("scan mismatch at generation %d", g)
		}
	}
	return elapsed, d, nil
}

func run(c config) (report, error) {
	out := report{Fixture: "resident-soak-v1", Config: c}
	if c.Rows < 3 || c.Rows > 1000000 || c.Collections < 1 || c.Collections > 20 || c.Readers < 1 || c.Readers > 64 || c.Requests < 1 || c.CheckEvery < 1 || c.UpdateEvery < 0 || c.Duration < 0 {
		return out, errors.New("invalid workload")
	}
	all := make([]collection, c.Collections)
	for j := range all {
		item := &all[j]
		start := time.Now()
		v, b, index, err := open(c.Rows, 0)
		if err != nil {
			return out, err
		}
		out.ColdOpenNS += time.Since(start).Nanoseconds()
		out.InputBytes += b
		out.IndexBytes += index
		item.view = v
		defer func() { item.view.Close() }()
		for i := 0; i < 4; i++ {
			if _, _, err = lookup(v, 0, i, true); err != nil {
				return out, err
			}
			out.ParityChecks++
		}
	}
	var wg sync.WaitGroup
	var mu sync.Mutex
	var next atomic.Uint64
	var failure error
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	var before, after runtime.MemStats
	runtime.ReadMemStats(&before)
	start := time.Now()
	// Bound sample storage for extended runs. Counters cover the full interval.
	samples := make([]int64, 0, 65536)
	var writer sync.Mutex
	for worker := 0; worker < c.Readers; worker++ {
		wg.Add(1)
		go func(worker int) {
			defer wg.Done()
			for j := 0; ctx.Err() == nil && (c.Duration == 0 && j < c.Requests || c.Duration > 0 && (j == 0 || time.Since(start) < c.Duration)); j++ {
				seq := int(next.Add(1))
				item := &all[(worker+j)%len(all)]
				check := seq%c.CheckEvery == 0
				item.RLock()
				latency, d, err := lookup(item.view, item.generation, j+worker, check)
				item.RUnlock()
				mu.Lock()
				if err != nil {
					out.Stale++
					failure = err
					cancel()
					mu.Unlock()
					return
				}
				if check {
					out.ParityChecks++
				}
				if len(d.Fallback) != 0 {
					out.Fallbacks++
				}
				native := int64(d.SelectionNS + d.MatchingNS + d.RankingNS)
				out.NativeNS += native
				out.TransportNS += latency.Nanoseconds() - native
				if len(samples) < cap(samples) {
					samples = append(samples, latency.Nanoseconds())
				} else {
					samples[out.Queries%cap(samples)] = latency.Nanoseconds()
				}
				out.Queries++
				mu.Unlock()
				if c.UpdateEvery > 0 && seq%c.UpdateEvery == 0 {
					writer.Lock()
					err = replace(item, c.Rows, &out, &mu)
					writer.Unlock()
					if err != nil {
						mu.Lock()
						failure = err
						mu.Unlock()
						cancel()
						return
					}
				}
			}
		}(worker)
	}
	wg.Wait()
	out.ElapsedNS = time.Since(start).Nanoseconds()
	runtime.ReadMemStats(&after)
	out.GoAllocBytes = after.TotalAlloc - before.TotalAlloc
	if failure != nil {
		return out, failure
	}
	out.QueriesPerSec = float64(out.Queries) * 1e9 / float64(out.ElapsedNS)
	slices.Sort(samples)
	p := func(n int) int64 { return samples[(len(samples)*n-1)/100] }
	out.P50NS = p(50)
	out.P95NS = p(95)
	out.P99NS = p(99)
	return out, nil
}

// Only writers hold the writer lock while staging. Readers pin the old view
// through their parity check. A failed load must leave it searchable.
func replace(item *collection, n int, out *report, mu *sync.Mutex) error {
	ctx := context.Background()
	if bad, _, err := (indicis.NativeClient{}).OpenChunked(ctx, []indicis.Record{{}}, indicis.ChunkedJSON); bad != nil || !errors.Is(err, indicis.ErrInvalid) {
		if bad != nil {
			bad.Close()
		}
		return errors.New("invalid replacement accepted")
	}
	if _, _, err := lookup(item.view, item.generation, 3, true); err != nil {
		return err
	}
	stopped, stop := context.WithCancel(ctx)
	stop()
	if _, err := item.view.Search(stopped, indicis.Query{}); !errors.Is(err, context.Canceled) {
		return errors.New("cancellation lost")
	}
	g := item.generation + 1
	v, b, _, err := open(n, g)
	if err != nil {
		return err
	}
	for i := 0; i < 4; i++ {
		if _, _, err = lookup(v, g, i, true); err != nil {
			v.Close()
			return err
		}
	}
	item.Lock()
	old := item.view
	item.view = v
	item.generation = g
	item.Unlock()
	old.Close()
	mu.Lock()
	out.ReplacementBytes += b
	out.Updates++
	out.Recoveries++
	out.Cancellations++
	out.ParityChecks += 5
	mu.Unlock()
	return nil
}
func main() {
	var c config
	flag.IntVar(&c.Rows, "rows", 5000, "rows per collection")
	flag.IntVar(&c.Collections, "collections", 1, "independent snapshots (1-20)")
	flag.IntVar(&c.Readers, "readers", 1, "concurrent readers (1-64)")
	flag.IntVar(&c.Requests, "queries", 160, "requests per reader")
	flag.IntVar(&c.CheckEvery, "check", 16, "verify every Nth query")
	flag.IntVar(&c.UpdateEvery, "update", 40, "replace every Nth query (0 disables)")
	flag.DurationVar(&c.Duration, "duration", 0, "override request count with a soak interval")
	flag.Parse()
	stats, err := run(c)
	if e := json.NewEncoder(os.Stdout).Encode(stats); e != nil {
		panic(e)
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
