// SPDX-License-Identifier: MIT
// Publish the shared browser test input with the Go writer.
package main

import (
	"encoding/json"
	"log"
	"os"

	"github.com/jmylchreest/indicis/go/search"
)

func main() {
	var docs []search.Doc
	if err := json.NewDecoder(os.Stdin).Decode(&docs); err != nil {
		log.Fatal(err)
	}
	opts := search.BuildOptions{Passages: true, SkipOversizedPassages: true}
	if len(os.Args) > 2 {
		opts.AnalyserID = os.Args[2]
	}
	if len(os.Args) > 3 && os.Args[3] == "fields" {
		_, err := search.BuildCollection(docs, search.DirWriter(os.Args[1]), opts, search.Collection{
			Engines: map[string]search.Engine{"parts": {Type: "fields-v1", Fields: []search.Field{
				{Name: "title", Source: "title", Weight: 3}, {Name: "body", Source: "body", Weight: 1},
			}}},
			Plans: map[string]search.Plan{"default": {Engines: []string{"parts"}}},
		})
		if err != nil {
			log.Fatal(err)
		}
		return
	}
	if _, err := search.Build(docs, search.DirWriter(os.Args[1]), opts); err != nil {
		log.Fatal(err)
	}
}
