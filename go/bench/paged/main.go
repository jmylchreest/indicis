// Command paged replays an ordered query set on one pinned, read-only generation.
package main

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"os"
	"time"

	"github.com/jmylchreest/indicis/go"
)

type sample struct {
	Generation   uint64
	Round, Query int
	ElapsedNS    int64
	ResultSHA256 string
	Pages        *indicis.PagedDiagnostics
}

func run(out io.Writer, path string, budget, workspace uint64, rounds int, terms []string) error {
	if path == "" || budget == 0 || workspace == 0 || rounds < 1 || len(terms) == 0 {
		return fmt.Errorf("supply -dir, positive budgets and rounds, and at least one query")
	}
	ctx := context.Background()
	reader, err := indicis.Open(ctx, path, indicis.OpenOptions{
		ReadOnly: true, Residency: indicis.ResidencyBudgeted,
		Budget: budget, Workspace: workspace, Shared: indicis.NewMemoryBudget(budget),
	})
	if err != nil {
		return err
	}
	defer reader.Close()
	gen, err := reader.Generation(ctx)
	if err != nil {
		return err
	}
	enc := json.NewEncoder(out)
	seen := make(map[string]string)
	for round := 0; round < rounds; round++ {
		for j, term := range terms {
			q := indicis.Query{Text: term, Limit: 10}
			start := time.Now()
			result, d, err := reader.SearchWithDiagnostics(ctx, q)
			elapsed := time.Since(start)
			if err != nil {
				return err
			}
			p := d.Paged
			if p == nil || p.PrimaryBytes > budget || p.AuxiliaryBytes > budget-p.PrimaryBytes {
				return fmt.Errorf("missing or over-budget paged counters at round %d query %d", round, j)
			}
			raw, err := json.Marshal(result)
			if err != nil {
				return err
			}
			digest := fmt.Sprintf("%x", sha256.Sum256(raw))
			if prev, ok := seen[term]; ok && prev != digest {
				return fmt.Errorf("ordered response changed at round %d query %d", round, j)
			}
			seen[term] = digest
			if err := enc.Encode(sample{gen, round, j, elapsed.Nanoseconds(), digest, p}); err != nil {
				return err
			}
		}
	}
	return nil
}

func main() {
	path := flag.String("dir", "", "committed index directory")
	budget := flag.Uint64("budget", 32<<20, "shared retention budget in bytes")
	workspace := flag.Uint64("workspace", 16<<20, "ranking workspace in bytes")
	rounds := flag.Int("rounds", 5, "passes through the positional query arguments")
	flag.Parse()
	if err := run(os.Stdout, *path, *budget, *workspace, *rounds, flag.Args()); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
