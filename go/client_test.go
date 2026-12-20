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
