package indicis

import (
	"context"
	"os"
	"testing"
)

func TestClient(t *testing.T) {
	bin := os.Getenv("INDICIS_BIN")
	if bin == "" {
		t.Skip("set INDICIS_BIN to a trusted CLI path")
	}
	c := Client{Binary: bin}
	results, err := c.Search(context.Background(), []Record{{Namespace: "a", ID: "1", Text: "git log"}}, Query{Text: "git"}, Query{Text: "xyz"})
	if err != nil || len(results) != 2 || results[0].Total != 1 || results[1].Total != 0 {
		t.Fatal("unexpected response", err)
	}
}

func TestRankedSpans(t *testing.T) {
	bin := os.Getenv("INDICIS_BIN")
	if bin == "" {
		t.Skip("set INDICIS_BIN to a trusted CLI path")
	}
	c := Client{Binary: bin, Weights: map[string]any{"policy": map[string]any{"text": map[string]any{"kind": "text", "analyzer": "identifier-1", "highlight": true}}}}
	results, err := c.Search(context.Background(), []Record{{Namespace: "docs", ID: "a", Text: "HTTPClient"}}, Query{Text: "client", Highlight: true, Context: map[string]any{"namespaces": map[string]int{"docs": 2}}})
	if err != nil || len(results) != 1 || len(results[0].Hits) != 1 {
		t.Fatal("ranked search failed", err)
	}
	h := results[0].Hits[0]
	if len(h.Spans) != 1 || h.Spans[0] != (Span{"text", 4, 10}) || h.Context["namespace"] != 2 {
		t.Fatal("invalid evidence")
	}
}

func TestEmbeddedDefault(t *testing.T) {
	got, err := (Client{}).Search(context.Background(), []Record{{Namespace: "a", ID: "1", Text: "git status"}}, Query{Text: "git"})
	if err != nil || len(got) != 1 || got[0].Total != 1 {
		t.Fatal(got, err)
	}
}
