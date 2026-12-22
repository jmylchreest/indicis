// Command fusion times the public purego call, including native marshalling.
package main

import (
	"encoding/json"
	"os"
	"time"

	"github.com/jmylchreest/indicis/go"
)

func main() {
	var c struct {
		Collections            []indicis.Collection
		Limit, Samples, Warmup int
	}
	if err := json.NewDecoder(os.Stdin).Decode(&c); err != nil {
		panic(err)
	}
	run := func() []indicis.ComposedHit {
		hits, err := indicis.Compose(c.Collections, c.Limit)
		if err != nil {
			panic(err)
		}
		return hits
	}
	for i := 0; i < c.Warmup; i++ {
		run()
	}
	times := make([]int64, c.Samples)
	for i := range times {
		start := time.Now()
		run()
		times[i] = time.Since(start).Nanoseconds()
	}
	if err := json.NewEncoder(os.Stdout).Encode(map[string]any{"hits": run(), "ns": times}); err != nil {
		panic(err)
	}
}
