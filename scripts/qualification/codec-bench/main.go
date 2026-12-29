// Compare explicit write policies on one fixed workload with an external Go consumer.
package main

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"time"

	i "github.com/jmylchreest/indicis/go"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}

func main() {
	ctx := context.Background()
	if len(os.Args) != 4 {
		panic("expected PATH CODEC write|read")
	}
	path, codec, mode := os.Args[1], i.RankedCodec(os.Args[2]), os.Args[3]
	const n = 40000
	switch mode {
	case "write":
		check(os.Mkdir(path, 0700))
		if os.Getenv("INDICIS_COMPACT_COLUMNS") == "1" {
			check(i.ConfigureCompactColumns(ctx, path, true))
		}
		db, err := (i.NativeClient{}).CreateWriterWithCodec(ctx, path, codec)
		check(err)
		defer db.Close()
		rows := make([]i.Record, n)
		for j := range rows {
			text := fmt.Sprintf("symbol_%d", j)
			if j%500 == 0 {
				text += " schedule"
			}
			rows[j] = i.Record{Namespace: "symbols", ID: fmt.Sprintf("%026d", j), Text: text, Fields: map[string]string{
				"kind": "function", "lang": "C", "path": fmt.Sprintf("src/kernel/group_%d/symbols.c", j/80),
				"signature": "void " + text + "(unsigned int value)", "definition": "", "documentation": ""}}
		}
		_, err = db.Commit(ctx, 1, i.Changes{Records: rows})
		check(err)
		names, err := filepath.Glob(filepath.Join(path, "block-*"))
		check(err)
		var size int64
		for _, name := range names {
			info, err := os.Stat(name)
			check(err)
			size += info.Size()
		}
		fmt.Printf("%s ranked block bytes %d\n", codec, size)
	case "read":
		var first, warm []time.Duration
		var expected [32]byte
		for j := 0; j < 20; j++ {
			start := time.Now()
			reader, err := i.OpenPagedDatabase(ctx, path, i.PageOptions{Cache: 64 << 20, Workspace: 8 << 20})
			check(err)
			for k := 0; k < 2; k++ {
				hits, _, err := reader.Search(ctx, i.Query{Text: "schedule", Limit: 20})
				elapsed := time.Since(start)
				check(err)
				if hits.Total != n/500 || len(hits.Hits) != 20 {
					panic("query mismatch")
				}
				data, err := json.Marshal(hits)
				check(err)
				digest := sha256.Sum256(data)
				if k == 0 && j == 0 {
					expected = digest
				}
				if digest != expected {
					panic("unstable result")
				}
				if k == 0 {
					first = append(first, elapsed)
				} else {
					warm = append(warm, elapsed)
				}
				start = time.Now()
			}
			reader.Close()
		}
		slices.Sort(first)
		slices.Sort(warm)
		fmt.Printf("%s fresh p95 %v warm p95 %v result %x\n", codec, first[18], warm[18], expected)
	default:
		panic("expected PATH CODEC write|read")
	}
}
