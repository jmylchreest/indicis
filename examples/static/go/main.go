// Build a static site from public documents, then exercise its native indexes.
package main

import (
	"encoding/json"
	"fmt"
	"os"
	"sort"
	"time"

	assets "github.com/jmylchreest/indicis/embed/go"
	"github.com/jmylchreest/indicis/embed/go/engines"
	"github.com/jmylchreest/indicis/go/search"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}

type object = map[string]any

func main() {
	var input struct {
		Documents  []search.Doc
		Queries    []string
		Analyzer   string
		Repeat     int
		Compact    *search.CompactOptions
		Collection *search.Collection
		Passages   bool
	}
	check(json.NewDecoder(os.Stdin).Decode(&input))
	root := os.Args[1]
	check(os.Mkdir(root, 0755))
	dst := search.DirWriter(root)
	pair := []string{"general", "structured"}
	plans := map[string]search.Plan{
		"default":  {Engines: []string{"general"}},
		"fields":   {Engines: []string{"structured"}},
		"combined": {Engines: pair, Fusion: search.RRF},
	}
	for _, fusion := range []string{search.WeightedRRF, search.Sum, search.Max} {
		plans[fusion] = search.Plan{Engines: pair, Fusion: fusion, Weights: []float64{1, 2}}
	}
	collection := search.Collection{Plans: plans, Engines: map[string]search.Engine{
		"general": {Type: search.BM25},
		"structured": {Type: search.Fields, Fields: []search.Field{
			{Name: "title", Weight: 4, Source: "title"},
			{Name: "body", Weight: 1, Source: "body"},
		}},
	}}
	if input.Collection != nil {
		collection = *input.Collection
		plans = collection.Plans
	}
	opts := search.BuildOptions{Passages: input.Passages, Fuzzy: true, AnalyserID: input.Analyzer}
	var manifest *search.Manifest
	var err error
	if input.Compact != nil {
		manifest, err = search.BuildCompact(input.Documents, dst, opts, collection, *input.Compact)
	} else {
		manifest, err = search.BuildCollection(input.Documents, dst, opts, collection)
	}
	check(err)
	files, err := assets.FromManifests(engines.All, manifest)
	check(err)
	for path, data := range files {
		check(dst.Put(path, []byte(data)))
	}
	if len(input.Queries) == 0 {
		return
	}
	reader, err := search.OpenLazy(os.DirFS(root))
	check(err)
	defer reader.Close()
	results := map[string]object{}
	for _, q := range input.Queries {
		results[q] = object{}
	}
	names := make([]string, 0, len(plans))
	for name := range plans {
		names = append(names, name)
	}
	sort.Strings(names)
	for _, name := range names {
		start := time.Now()
		for i := 0; i < input.Repeat; i++ {
			for _, q := range input.Queries {
				hits, err := reader.Query(q, 0, name)
				check(err)
				rows := make([][2]any, len(hits))
				for j, h := range hits {
					rows[j] = [2]any{h.ID, h.Score}
				}
				results[q][name] = rows
			}
		}
		fmt.Fprintf(os.Stderr, "Go %s %.1f us/query\n", name, float64(time.Since(start).Microseconds())/float64(input.Repeat*len(input.Queries)))
	}
	check(json.NewEncoder(os.Stdout).Encode(results))
}
