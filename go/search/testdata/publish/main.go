// SPDX-License-Identifier: MIT
// Publish the shared browser test input with the pure Go writer.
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
	if _, err := search.Build(docs, search.DirWriter(os.Args[1]), search.BuildOptions{Passages: true}); err != nil {
		log.Fatal(err)
	}
}
