//go:build indicis_native && cgo

package main

import (
	"context"
	"fmt"

	search "github.com/jmylchreest/colophon/search"
	indicis "github.com/jmylchreest/indicis/go"
)

func init() { extra = compareNative }
func compareNative(records []indicis.Record, base *search.Index) {
	ctx := context.Background()
	q := indicis.Query{Text: "search", Analyser: "simple-1", Fuzzy: true, Limit: 10}
	fmt.Println("native one-shot", median(11, func() { _, err := (indicis.NativeClient{}).Search(ctx, records, q); check(err) }))
	idx, e := (indicis.NativeClient{}).Open(ctx, records)
	check(e)
	defer idx.Close()
	for _, q := range []indicis.Query{{Text: "search", Limit: 10}, {Text: "search", Analyser: "simple-1", Limit: 10}, {Text: "search", Analyser: "simple-1", Fuzzy: true, Limit: 10}} {
		t := median(31, func() { _, err := idx.Search(ctx, q); check(err) })
		fmt.Println("resident", q.Analyser, "fuzzy", q.Fuzzy, t)
	}
	matched, n := 0, 0
	for _, q := range queries {
		want := base.Search(q, 10)
		if len(want) == 0 {
			continue
		}
		n++
		got, err := idx.Search(ctx, indicis.Query{Text: q, Analyser: "simple-1", Fuzzy: true, Limit: 10})
		check(err)
		if len(got[0].Hits) > 0 && got[0].Hits[0].ID == want[0].ID {
			matched++
		}
	}
	fmt.Println("resident top hits", matched, "of", n)
}
