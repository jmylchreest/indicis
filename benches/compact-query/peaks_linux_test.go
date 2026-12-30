//go:build indicis_local

// SPDX-License-Identifier: MIT
// Run as a go/search test via the overlay described in README.md.
package search

import (
	"os"
	"runtime"
	"testing"
	"time"

	"github.com/ebitengine/purego"
)

func TestCompactPeaks(t *testing.T) {
	query := QueryCompact
	switch os.Getenv("INDICIS_QUERY") {
	case "OneShot":
	case "Published":
		query = publishedQuery
	default:
		t.Fatal("set INDICIS_QUERY to OneShot or Published")
	}
	probe, err := purego.Dlopen(os.Getenv("INDICIS_HEAP_PROBE"), purego.RTLD_NOW|purego.RTLD_LOCAL)
	if err != nil {
		t.Fatal(err)
	}
	defer purego.Dlclose(probe)
	var live func() uintptr
	purego.RegisterLibFunc(&live, probe, "live_native")

	run := compactQueryBenchmark(t)
	Analyse("warm") // Exclude decompression and loading of the embedded library.
	runtime.GC()
	var stats runtime.MemStats
	runtime.ReadMemStats(&stats)
	baseGo, baseNative := stats.HeapAlloc, live()
	peakGo, peakNative := baseGo, baseNative
	samples := 0
	done, finished := make(chan struct{}), make(chan struct{})
	tick := time.NewTicker(100 * time.Microsecond)
	defer tick.Stop()
	go func() {
		defer close(finished)
		for {
			samples++
			peakNative = max(peakNative, live())
			runtime.ReadMemStats(&stats)
			peakGo = max(peakGo, stats.HeapAlloc)
			select {
			case <-done:
				return
			case <-tick.C:
			}
		}
	}()
	_, err = run(query)
	close(done)
	<-finished
	if err != nil {
		t.Fatal(err)
	}
	// Take a final sample after decoding the last result cards.
	runtime.ReadMemStats(&stats)
	peakGo = max(peakGo, stats.HeapAlloc)
	t.Logf("%s peak Go %d B (+%d), native %d B (+%d), %d samples",
		os.Getenv("INDICIS_QUERY"), peakGo, peakGo-baseGo, peakNative, peakNative-baseNative, samples)
}
