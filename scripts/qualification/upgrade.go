package main

import (
	"context"
	"fmt"
	"os"

	i "github.com/jmylchreest/indicis/go"
)

func must(e error) {
	if e != nil {
		panic(e)
	}
}

func main() {
	ctx := context.Background()
	dir := os.Args[1]
	if os.Args[2] == "seed" {
		d, e := (i.NativeClient{}).CreateDatabase(ctx, dir)
		must(e)
		defer d.Close()
		s, e := d.Commit(ctx, 1, i.Changes{Records: []i.Record{{Namespace: "events", ID: "1", Text: "old"}, {Namespace: "events", ID: "2", Text: "keep"}, {Namespace: "events", ID: "3", Text: "remove"}}})
		must(e)
		s, e = d.PublishDirectory(ctx, s.Generation)
		must(e)
		s, e = d.PublishPostings(ctx, s.Generation)
		must(e)
		fmt.Println("seed", s)
		return
	}
	d, e := i.OpenDatabase(ctx, dir)
	must(e)
	check := func(term string, count int) {
		r, _, e := d.Search(ctx, i.Query{Text: term, Limit: 10})
		must(e)
		if r.Total != count {
			panic(fmt.Sprintf("query %q returned %d, expected %d", term, r.Total, count))
		}
	}
	check("keep", 1)
	check("old", 1)
	check("remove", 1)
	s, e := d.Stats(ctx)
	must(e)
	s, e = d.Commit(ctx, s.Generation, i.Changes{Records: []i.Record{{Namespace: "events", ID: "1", Text: "replacement"}}, Delete: []i.Key{{Namespace: "events", ID: "3"}}})
	must(e)
	m, e := d.Compact(ctx, i.CompactionBudget{Buckets: 32, Bytes: 16 << 20, Force: true})
	must(e)
	fmt.Println("new", s, m)
	d.Close()
	d, e = i.OpenDatabase(ctx, dir)
	must(e)
	defer d.Close()
	check("old", 0)
	check("replacement", 1)
	check("keep", 1)
	check("remove", 0)
}
