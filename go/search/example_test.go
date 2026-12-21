// SPDX-License-Identifier: MIT
package search_test

import (
	"fmt"

	"github.com/jmylchreest/indicis/go/search"
)

func ExampleNewIndex() {
	docs := []search.Doc{
		{ID: "guide", Title: "Deployment guide", Body: "Roll back a release"},
	}
	index, err := search.NewIndex(docs, search.BuildOptions{})
	if err != nil {
		panic(err)
	}
	for _, hit := range index.Search("deploy", 5) {
		fmt.Println(hit.Title)
	}
	// Output: Deployment guide
}
