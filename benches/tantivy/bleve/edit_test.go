package bleve_test

import (
	"encoding/json"
	"os"
	"path/filepath"
	"slices"
	"testing"

	"github.com/blevesearch/bleve/v2"
)

func TestEditTrace(t *testing.T) {
	data, err := os.ReadFile("../edits.json")
	if err != nil {
		t.Fatal(err)
	}
	var steps []struct {
		Label  string
		Put    map[string]string
		Delete []string
		Want   map[string][]string
	}
	if err := json.Unmarshal(data, &steps); err != nil {
		t.Fatal(err)
	}
	if len(steps) != 4 {
		t.Fatal("missing edit steps")
	}
	index, err := bleve.New(filepath.Join(t.TempDir(), "index"), bleve.NewIndexMapping())
	if err != nil {
		t.Fatal(err)
	}
	defer index.Close()
	for _, step := range steps {
		batch := index.NewBatch()
		for _, id := range step.Delete {
			batch.Delete(id)
		}
		for id, text := range step.Put {
			if err := batch.Index(id, map[string]string{"text": text}); err != nil {
				t.Fatal(err)
			}
		}
		if err := index.Batch(batch); err != nil {
			t.Fatal(err)
		}
		if len(step.Want) != 5 {
			t.Fatal("missing probes", step.Label)
		}
		for term, want := range step.Want {
			q := bleve.NewTermQuery(term)
			q.SetField("text")
			hits, err := index.Search(bleve.NewSearchRequestOptions(q, 20, 0, false))
			if err != nil {
				t.Fatal(err)
			}
			var ids []string
			for _, hit := range hits.Hits {
				ids = append(ids, hit.ID)
			}
			slices.Sort(ids)
			if hits.Total != uint64(len(want)) || !slices.Equal(ids, want) {
				t.Fatalf("%s %s got %d %v, want %v", step.Label, term, hits.Total, ids, want)
			}
		}
	}
}
