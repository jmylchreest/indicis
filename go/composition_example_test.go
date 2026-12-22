package indicis_test

import (
	"fmt"

	"github.com/jmylchreest/indicis/go"
)

func ExampleCompose() {
	docs := indicis.Collection{Source: "docs", Fusion: indicis.WeightedRRF, Inputs: []indicis.Ranking{
		{Engine: "title", Weight: 3, Ranked: []indicis.Candidate{{ID: "install", Score: 1}}},
		{Engine: "body", Weight: 1, Ranked: []indicis.Candidate{{ID: "setup", Score: 90}, {ID: "install", Score: 20}}},
	}}
	blog := indicis.Collection{Source: "blog", Fusion: indicis.RRF, Inputs: []indicis.Ranking{
		{Engine: "text", Weight: 1, Ranked: []indicis.Candidate{{ID: "install", Score: 9}}},
	}}
	hits, err := indicis.Compose([]indicis.Collection{docs, blog}, 2)
	if err != nil {
		panic(err)
	}
	for _, h := range hits {
		fmt.Println(h.Source, h.ID, len(h.Contributions))
	}
	// Output:
	// docs install 2
	// blog install 1
}
