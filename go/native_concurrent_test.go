package indicis

import (
	"context"
	"strconv"
	"sync"
	"testing"
)

func TestEmbeddedConcurrentCalls(t *testing.T) {
	ctx := context.Background()
	var wg sync.WaitGroup
	for i := 0; i < 8; i++ {
		wg.Add(1)
		go func(id string) {
			defer wg.Done()
			r, err := (NativeClient{}).Open(ctx, []Record{{Namespace: "history", ID: id, Text: "λ git status"}})
			if err != nil {
				t.Error(err)
				return
			}
			defer r.Close()
			// Repeated calls must reuse the same pair of callback trampolines.
			for n := 0; n < 300; n++ {
				got, err := r.Search(ctx, Query{Text: "λ"})
				if err != nil || len(got) != 1 || len(got[0].Hits) != 1 || got[0].Hits[0].ID != id {
					t.Errorf("incorrect resident response for %s: %v", id, err)
					return
				}
			}
		}(strconv.Itoa(i))
	}
	wg.Wait()
}
