// Run from the Colophon search module with the absolute Indicis binary path.
package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	search "github.com/jmylchreest/colophon/search"
	"math"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"time"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}
func main() {
	n, err := strconv.Atoi(os.Args[2])
	check(err)
	dir, err := os.MkdirTemp("", "publication")
	check(err)
	defer os.RemoveAll(dir)
	docs := make([]search.Doc, n)
	for i := range docs {
		docs[i] = search.Doc{ID: strconv.Itoa(i), Title: "Git", Body: fmt.Sprintf("log row%d", i)}
	}
	docs[n-1].Body += " canary"
	idx, err := search.NewIndex(docs, search.BuildOptions{})
	check(err)
	_, err = idx.Emit(search.DirWriter(filepath.Clean(dir)))
	check(err)
	for _, term := range []string{"git", "canary", "absent"} {
		var native, cli []time.Duration
		for range 5 {
			start := time.Now()
			expected := idx.Search(term, 10)
			native = append(native, time.Since(start))
			input, err := json.Marshal(map[string]any{"text": term, "limit": 10})
			check(err)
			cmd := exec.Command(os.Args[1], "colophon", dir)
			cmd.Stdin = bytes.NewReader(input)
			start = time.Now()
			data, err := cmd.Output()
			check(err)
			cli = append(cli, time.Since(start))
			var got []struct {
				ID    string
				Score float64
			}
			check(json.Unmarshal(data, &got))
			if len(got) != len(expected) {
				panic("length mismatch")
			}
			for i, v := range got {
				if v.ID != expected[i].ID || math.Abs(v.Score-expected[i].Score) > 1e-9 {
					panic("rank mismatch")
				}
			}
		}
		for _, a := range [][]time.Duration{native, cli} {
			sort.Slice(a, func(i, j int) bool { return a[i] < a[j] })
		}
		fmt.Println(term, "Go memory", native[2], "Rust fresh CLI", cli[2])
	}
}
