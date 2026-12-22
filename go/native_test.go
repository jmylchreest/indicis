package indicis

import (
	"context"
	"errors"
	"os"
	"reflect"
	"strconv"
	"strings"
	"sync"
	"testing"
)

func TestNativeSymbolLookup(t *testing.T) {
	if err := NativeAvailable(); err != nil {
		t.Fatal(err)
	}
	weights := map[string]any{"policy": map[string]any{"text": map[string]any{"kind": "text", "analyzer": "identifier-1"}, "language": map[string]any{"kind": "keywords", "project": true, "aggregate": true}}}
	native := NativeClient{Weights: weights}
	records := []Record{{Namespace: "aide", ID: "1", Text: "HTTPClient", Tags: map[string][]string{"language": {"go", "go"}}}}
	queries := []Query{{Text: "client", Select: []string{"language"}, Facets: []string{"language"}, Aggregate: &Aggregate{By: []string{"language"}}}, {Text: "absent"}}
	ctx := context.Background()
	got, err := native.Search(ctx, records, queries...)
	if err != nil || len(got) != 2 || got[0].Facets["language"]["go"] != 1 || got[0].Aggregate.Children["go"].Count != 1 || got[1].Total != 0 {
		t.Fatal("unexpected native response", err)
	}
	if bin := os.Getenv("INDICIS_BIN"); bin != "" {
		want, err := (Client{Binary: bin, Weights: weights}).Search(ctx, records, queries...)
		if err != nil || !reflect.DeepEqual(got, want) {
			t.Fatal("transport mismatch", err)
		}
	}
	if _, err := native.Search(ctx, records, Query{Select: []string{"text"}}); err == nil {
		t.Fatal("projected private field")
	}
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	if _, err := native.Search(cancelled, records); err != context.Canceled {
		t.Fatal("cancellation")
	}
}

func TestResident(t *testing.T) {
	ctx := context.Background()
	c := NativeClient{}
	rows := []Record{{Namespace: "n", ID: "1", Text: "git log"}}
	index, err := c.Open(ctx, rows)
	if err != nil {
		t.Fatal(err)
	}
	defer index.Close()
	for _, term := range []string{"git", "xyz", "log"} {
		q := Query{Text: term, Order: "recent"}
		got, err := index.Search(ctx, q)
		want, e := c.Search(ctx, rows, q)
		if err != nil || e != nil || !reflect.DeepEqual(got, want) {
			t.Fatal("mismatch", err, e)
		}
	}
	index.Close()
	if _, err := index.Search(ctx, Query{}); err == nil {
		t.Fatal("closed")
	}
}

func TestResidentConcurrentClose(t *testing.T) {
	ctx := context.Background()
	idx, err := (NativeClient{}).Open(ctx, []Record{{Namespace: "a", ID: "1", Text: "cmd"}})
	if err != nil {
		t.Fatal(err)
	}
	copyOfIndex := *idx
	var group sync.WaitGroup
	for i := 0; i < 16; i++ {
		group.Add(1)
		go func() {
			defer group.Done()
			out, err := idx.Search(ctx, Query{Text: "cmd"})
			if err == nil && out[0].Total != 1 {
				t.Error("unexpected hits")
			}
		}()
	}
	copyOfIndex.Close()
	group.Wait()
	if _, err := idx.Search(ctx, Query{}); err == nil {
		t.Fatal("copy did not close shared handle")
	}
}

func BenchmarkNativeReuse(b *testing.B) {
	ctx := context.Background()
	rows := make([]Record, 10000)
	for i := range rows {
		rows[i] = Record{Namespace: "a", ID: strconv.Itoa(i), Text: "git row" + strconv.Itoa(i), Time: int64(i)}
	}
	c := NativeClient{}
	hot, err := c.Open(ctx, rows)
	if err != nil {
		b.Fatal(err)
	}
	defer hot.Close()
	q := Query{Text: "git", Order: "recent", Limit: 10}
	b.Run("batch", func(b *testing.B) {
		for i := 0; i < b.N; i++ {
			if _, err := c.Search(ctx, rows, q); err != nil {
				b.Fatal(err)
			}
		}
	})
	b.Run("resident", func(b *testing.B) {
		for i := 0; i < b.N; i++ {
			if _, err := hot.Search(ctx, q); err != nil {
				b.Fatal(err)
			}
		}
	})
}

func TestPublicErrorIdentity(t *testing.T) {
	if _, err := BuildSegment([]Record{{Namespace: "a", ID: strings.Repeat("a", 1025)}}, nil); !errors.Is(err, ErrLimit) {
		t.Fatal(err)
	}
	if _, err := BuildSegment([]Record{{Namespace: "a"}}, nil); !errors.Is(err, ErrInvalid) {
		t.Fatal(err)
	}
	c := NativeClient{}
	ctx := context.Background()
	records := []Record{{Namespace: "a", ID: "1", Text: "test"}}
	query := Query{Text: strings.Repeat("q", 4097)}
	if _, err := c.Search(ctx, records, query); !errors.Is(err, ErrLimit) {
		t.Fatal(err)
	}
	r, err := c.Open(ctx, records)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if _, err = r.Search(ctx, query); !errors.Is(err, ErrLimit) {
		t.Fatal(err)
	}
	r.Close()
	if _, err = r.Search(ctx, query); !errors.Is(err, ErrClosed) {
		t.Fatal(err)
	}
}
