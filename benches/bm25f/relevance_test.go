package bm25f

import (
	"fmt"
	"sort"
	"strings"
	"testing"
	"time"

	"github.com/blevesearch/bleve/v2"
	"github.com/blevesearch/bleve/v2/search/query"
)

type judgement struct{ Query, ID string }

func heldOut() ([]Document, []judgement, []judgement) {
	var docs []Document
	var prose, symbol []judgement
	add := func(id, name, body string) {
		docs = append(docs, Document{id, strings.ToLower(name), strings.ToLower(body), "public", true})
	}
	// Same spellings, roles and permuted IDs as TestContextJudgements.
	for index, name := range []string{"SearchSymbols", "find_document", "BuscarÍndice", "Διάβασε", "KäytäPalvelua", "读取配置", "АнализКода", "索引検索"} {
		for i, role := range []string{"declaration", "mock", "implementation", "generated", "implementation"} {
			id := fmt.Sprintf("%s/%d", name, (index+i)%5)
			body := role
			if i == 2 {
				body += strings.Repeat(" "+name, 2) + strings.Repeat(" comment", 80)
				symbol = append(symbol, judgement{strings.ToLower(name), id})
			}
			add(id, name, body)
		}
		for i := 0; i < 3; i++ {
			add(fmt.Sprintf("caller%d/%d", index, i), "caller", strings.Repeat(name+" ", 12))
		}
	}
	for i, pair := range [][3]string{
		{"decision", "cache expiry", "cache expiry policy"},
		{"memory", "restore snapshot", "restore snapshot"},
		{"documentation", "symbol lookup", "symbol lookup guide"},
		{"decision", "retain history", "retain history"},
		{"memory", "rotate keys", "rotate keys safely"},
		{"documentation", "parser options", "parser options"},
		{"memory", "queue retries", "queue retries policy"},
		{"decision", "offline mode", "offline mode"},
	} {
		id := fmt.Sprint("target", i)
		prose = append(prose, judgement{pair[1], id})
		add(id, pair[2], pair[0]+" "+pair[1])
		for j := 0; j < 7; j++ {
			name := pair[0]
			if i%2 == 0 {
				name = pair[1] + " archived"
			}
			add(fmt.Sprintf("old%d/%d", i, j), name, strings.Repeat(pair[1]+" ", j+1)+strings.Repeat(" note", 80))
		}
	}
	return docs, prose, symbol
}

func bleveResults(t *testing.T, docs []Document, queries []string) []Result {
	index, err := bleve.NewMemOnly(bleve.NewIndexMapping())
	if err != nil {
		t.Fatal(err)
	}
	defer index.Close()
	for _, d := range docs {
		if err = index.Index(d.ID, map[string]string{"name": d.Name, "body": d.Body}); err != nil {
			t.Fatal(err)
		}
	}
	var results []Result
	for _, text := range queries {
		var samples []int64
		var result Result
		for range 21 {
			start := time.Now()
			q := bleve.NewMatchQuery(text)
			q.SetOperator(query.MatchQueryOperatorAnd)
			hits, err := index.Search(bleve.NewSearchRequestOptions(q, 100, 0, false))
			if err != nil {
				t.Fatal(err)
			}
			result.Hits = nil
			for _, h := range hits.Hits {
				result.Hits = append(result.Hits, Hit{ID: h.ID, Score: h.Score})
			}
			samples = append(samples, time.Since(start).Nanoseconds())
		}
		sort.Slice(samples, func(i, j int) bool { return samples[i] < samples[j] })
		result.MedianNS = samples[10]
		results = append(results, result)
	}
	return results
}

func TestHeldOut(t *testing.T) {
	docs, prose, symbol := heldOut()
	all := append(prose, symbol...)
	var queries []string
	for _, j := range all {
		queries = append(queries, j.Query)
	}
	base := Profile{K1: 1.2, B: [2]float64{0.25, 0.75}}
	shared, split, bonus := base, base, base
	shared.B[0] = 0.75
	pooled := shared
	pooled.SharedLength = true
	split.PerFieldSaturation = true
	bonus.NameBonus = 2
	var reference []int
	for _, model := range []struct {
		name string
		p    Profile
	}{
		{"literal", Profile{Literal: true}},
		{"literal+name", Profile{Literal: true, NameBonus: 2}},
		{"pooled", pooled}, {"shared", shared}, {"bm25f", base}, {"split", split}, {"bm25f+name", bonus}, {"bleve", Profile{}},
	} {
		var results []Result
		if model.name == "bleve" {
			results = bleveResults(t, docs, queries)
		} else {
			results = run(t, Experiment{docs, "public", queries, model.p})
		}
		for group, judgements := range [][]judgement{prose, symbol} {
			top5, regressions := 0, 0
			var mrr float64
			var times []int64
			for i, j := range judgements {
				offset := group*len(prose) + i
				result := results[offset]
				times = append(times, result.MedianNS)
				rank := 101
				for k, h := range result.Hits {
					if h.ID == j.ID {
						rank = k + 1
						break
					}
				}
				if rank <= 5 {
					top5++
				}
				if rank <= 100 {
					mrr += 1 / float64(rank)
				}
				if model.name == "literal" {
					reference = append(reference, rank)
				} else if rank > reference[offset] {
					regressions++
				}
			}
			sort.Slice(times, func(i, j int) bool { return times[i] < times[j] })
			t.Logf("%s %d %d %.3f %d %d", model.name, group, top5, mrr/float64(len(judgements)), regressions, times[3])
		}
	}
}
