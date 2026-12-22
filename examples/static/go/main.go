// Build a static site from public documents, then exercise its native indexes.
package main

import (
	"encoding/json"
	"fmt"
	"os"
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

func encode(v any) []byte {
	b, err := json.Marshal(v)
	check(err)
	return b
}

func main() {
	var input struct {
		Documents []search.Doc
		Queries   []string
		Analyzer  string
		Repeat    int
	}
	check(json.NewDecoder(os.Stdin).Decode(&input))
	root := os.Args[1]
	check(os.Mkdir(root, 0755))
	dst := search.DirWriter(root)
	indexes := map[string]*search.Manifest{}
	results := object{}
	for _, name := range []string{"full", "title", "body"} {
		docs := append([]search.Doc(nil), input.Documents...)
		for i := range docs {
			switch name {
			case "body":
				docs[i].Title = ""
			case "title":
				docs[i].Body = ""
			}
		}
		filename := name + ".json"
		index, err := search.Build(docs, dst, search.BuildOptions{ManifestName: filename, Fuzzy: true, AnalyserID: input.Analyzer})
		check(err)
		// Score each field independently but always hydrate the original document.
		if name != "full" {
			for id, d := range index.Docs {
				d.Frag = indexes["full"].Docs[id].Frag
				index.Docs[id] = d
			}
			check(dst.Put(filename, encode(index)))
		}
		indexes[name] = index
		reader, err := search.OpenLazyManifest(os.DirFS(root), filename)
		check(err)
		queries := object{}
		start := time.Now()
		for i := 0; i < input.Repeat; i++ {
			for _, q := range input.Queries {
				hits, err := reader.Search(q, 0)
				check(err)
				rows := make([][2]any, len(hits))
				for j, h := range hits {
					rows[j] = [2]any{h.ID, h.Score}
				}
				queries[q] = rows
			}
		}
		fmt.Fprintf(os.Stderr, "Go %s %.1f us/query\n", name, float64(time.Since(start).Microseconds())/float64(input.Repeat*len(input.Queries)))
		results[name] = queries
		reader.Close()
	}
	manifest := object{
		"v": 2, "analyzer": input.Analyzer,
		"engines": object{
			"general": object{"type": "bm25-v1", "ranking": "bm25-v1", "index": indexes["full"]},
			"structured": object{"type": "fields-v1", "ranking": "best-field-v1", "fields": []object{
				{"name": "title", "weight": 4, "index": indexes["title"]},
				{"name": "body", "weight": 1, "index": indexes["body"]},
			}},
		},
		"plans": object{
			"default":  object{"engines": []string{"general"}},
			"fields":   object{"engines": []string{"structured"}},
			"combined": object{"engines": []string{"general", "structured"}, "fusion": "rrf-v1"},
		},
	}
	check(dst.Put("manifest.json", encode(manifest)))
	files, err := assets.FromManifests(engines.All, manifest)
	check(err)
	for path, data := range files {
		check(dst.Put(path, []byte(data)))
	}
	check(json.NewEncoder(os.Stdout).Encode(results))
}
