// Compare a build-time Indicis publisher with Colophon's in-process Go reader.
// Use only a trusted local checkout and public documentation.
package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"math"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"time"

	search "github.com/jmylchreest/colophon/search"
	indicis "github.com/jmylchreest/indicis/go"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}
func read(path string) []byte { b, e := os.ReadFile(path); check(e); return b }
func median(n int, f func()) time.Duration {
	f()
	times := make([]time.Duration, n)
	for i := range times {
		t := time.Now()
		f()
		times[i] = time.Since(t)
	}
	slices.Sort(times)
	return times[n/2]
}
func publish(binary, dir string, docs []search.Doc) {
	rows := make([]map[string]string, len(docs))
	for i, d := range docs {
		rows[i] = map[string]string{"id": d.ID, "url": d.URL, "title": d.Title, "body": d.Body}
	}
	data, e := json.Marshal(rows)
	check(e)
	cmd := exec.Command(binary, "publish", dir)
	cmd.Stdin = bytes.NewReader(data)
	cmd.Stderr = os.Stderr
	check(cmd.Run())
}
func open(dir string) *search.Index { idx, e := search.Open(os.DirFS(dir)); check(e); return idx }
func equal(want, got []search.Result) {
	if len(want) != len(got) {
		panic("result count mismatch")
	}
	for i, w := range want {
		g := got[i]
		if w.ID != g.ID || math.Abs(w.Score-g.Score) > 1e-9 || w.Title != g.Title || w.URL != g.URL {
			panic(fmt.Sprintf("rank mismatch at %d: %s vs %s", i, w.ID, g.ID))
		}
	}
}
func lookup(binary, dir, q string) []search.Result {
	cmd := exec.Command(binary, "colophon", dir)
	b, e := json.Marshal(map[string]any{"text": q, "limit": 10, "fuzzy": true})
	check(e)
	cmd.Stdin = bytes.NewReader(b)
	raw, e := cmd.Output()
	check(e)
	var rows []struct {
		ID    string
		Score float64
		Card  struct{ Title, URL string }
	}
	check(json.Unmarshal(raw, &rows))
	out := make([]search.Result, len(rows))
	for i, r := range rows {
		out[i] = search.Result{ID: r.ID, Score: r.Score, Title: r.Card.Title, URL: r.Card.URL}
	}
	return out
}

func paired(base, reopened *search.Index, q string) (time.Duration, time.Duration) {
	var times [2][]time.Duration
	indexes := [2]*search.Index{base, reopened}
	for i := 0; i < 51; i++ {
		for j := 0; j < 2; j++ {
			k := (i + j) % 2
			start := time.Now()
			indexes[k].Search(q, 10)
			times[k] = append(times[k], time.Since(start))
		}
	}
	for _, t := range times {
		slices.Sort(t)
	}
	return times[0][25], times[1][25]
}

var extra func([]indicis.Record, *search.Index)
var queries = []string{"search", "searhc", "build", "theme", "colophon", "manual", "index", "markdown", "version", "site search", "static assets", "absentxyz"}

func main() {
	if len(os.Args) != 3 {
		panic("expected absolute Indicis executable and Colophon checkout")
	}
	binary, repo := os.Args[1], os.Args[2]
	files, e := exec.Command("git", "-C", repo, "ls-files", "-z", "docs/*.md", "site/*.md").Output()
	check(e)
	var docs []search.Doc
	for _, path := range strings.Split(string(files), "\x00") {
		if path == "" {
			continue
		}
		docs = append(docs, search.Doc{ID: path, URL: "/" + path, Title: filepath.Base(path), Body: string(read(filepath.Join(repo, path)))})
	}
	if len(docs) == 0 {
		panic("no documents")
	}
	config := search.BuildOptions{Fuzzy: true}
	var base *search.Index
	build := median(5, func() { base, e = search.NewIndex(docs, config); check(e) })
	tmp, e := os.MkdirTemp("", "indicis-v1-")
	check(e)
	defer os.RemoveAll(tmp)
	var dir string
	var records []indicis.Record
	for _, d := range docs {
		records = append(records, indicis.Record{Namespace: "docs", ID: d.ID, Text: d.Title + " " + d.Body})
	}
	i := 0
	pub := median(5, func() { i++; dir = filepath.Join(tmp, fmt.Sprint(i)); publish(binary, dir, docs) })
	goPub := median(5, func() {
		i++
		_, err := search.Build(docs, search.DirWriter(filepath.Join(tmp, fmt.Sprint(i))), config)
		check(err)
	})
	var idx *search.Index
	load := median(5, func() { idx = open(dir) })
	fmt.Println("documents", len(docs), "Go build", build, "Go publish", goPub, "Indicis publish", pub, "Go open", load)
	if idx.Len() != len(docs) {
		panic("missing documents")
	}
	missing := 0
	var manifest struct {
		Docs map[string]struct{ Frag string }
	}
	check(json.Unmarshal(read(filepath.Join(dir, "manifest.json")), &manifest))
	for _, entry := range manifest.Docs {
		if !filepath.IsLocal(entry.Frag) {
			panic("invalid fragment path")
		}
		var fragment struct{ Text string }
		check(json.Unmarshal(read(filepath.Join(dir, entry.Frag)), &fragment))
		if fragment.Text == "" {
			missing++
		}
	}
	fmt.Println("missing snippet bodies", missing)
	for _, q := range queries {
		want := base.Search(q, 10)
		equal(want, idx.Search(q, 10))
		equal(want, lookup(binary, dir, q))
		a, b := paired(base, idx, q)
		fmt.Println(q, "hits", len(want), "Go", a, "Go reopened", b)
	}
	fmt.Println("CLI search", median(11, func() { lookup(binary, dir, "search") }))
	client := indicis.Client{Binary: binary}
	fmt.Println("Go Client.Search", median(11, func() {
		_, err := client.Search(context.Background(), records, indicis.Query{Text: "search", Limit: 10, Analyser: "simple-1", Fuzzy: true})
		check(err)
	}))
	tests := 0
	for _, fixture := range []string{"fixture", "unicode", "casing"} {
		path := filepath.Join(repo, "search", "testdata", fixture)
		var golden map[string][]search.Result
		check(json.Unmarshal(read(filepath.Join(path, "expected.json")), &golden))
		ref := open(path)
		for q, want := range golden {
			equal(want, ref.Search(q, 10))
			equal(want, lookup(binary, path, q))
			tests++
		}
	}
	fmt.Println("golden queries", tests)
	if extra != nil {
		extra(records, base)
	}
}
