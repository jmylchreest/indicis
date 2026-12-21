package indicis

import (
	"context"
	"fmt"
	"reflect"
	"testing"
)

// Freeze the host preference before evaluating these held-out families.
// Targets are used only to judge returned IDs.
func TestContextJudgements(t *testing.T) {
	names := []string{"SearchSymbols", "find_document", "BuscarÍndice", "Διάβασε", "KäytäPalvelua", "读取配置", "АнализКода", "索引検索"}
	ctx := context.Background()
	var rows []Record
	for index, name := range names {
		for i, role := range []string{"declaration", "mock", "implementation", "generated", "implementation"} {
			pkg := "local"
			if i == 4 {
				pkg = "other"
			}
			rows = append(rows, Record{Namespace: "public", ID: fmt.Sprintf("%s/%d", name, (i+index)%5), Text: name, Fields: map[string]string{"role": role, "package": pkg}})
		}
		rows = append(rows, Record{Namespace: "excluded", ID: name, Text: name, Fields: map[string]string{"role": "implementation", "package": "local"}})
	}
	c := NativeClient{Weights: map[string]any{"policy": map[string]any{"text": map[string]any{"kind": "text"}, "package": map[string]any{"kind": "keyword", "filter": true}, "role": map[string]any{"kind": "keyword", "filter": true}}}}
	view, err := c.Open(ctx, rows)
	if err != nil {
		t.Fatal(err)
	}
	defer view.Close()
	if err = view.Configure(ctx, ResidentOptions{Engines: []Engine{Trigram}, Budget: 4 << 20}); err != nil {
		t.Fatal(err)
	}
	preference := func(field, value string) any {
		return map[string]any{"filter": map[string]any{"eq": []string{field, value}}, "weight": 0.25}
	}
	policies := []map[string]any{nil, {"preferences": []any{preference("role", "implementation")}}, {"preferences": []any{preference("role", "implementation"), preference("package", "local")}}}
	wantFirst := [][3]int{{1, 4, 8}, {2, 4, 0}, {2, 0, 0}, {1, 4, 8}, {0, 0, 0}}
	for fi, family := range []string{"implementation", "external", "declaration", "fragment", "negative"} {
		for profile, context := range policies {
			top := 0
			var reciprocal float64
			for index, name := range names {
				id := func(role int) string { return fmt.Sprintf("%s/%d", name, (role+index)%5) }
				target := id(2)
				q := Query{Text: name, Namespaces: []string{"public"}, Limit: 10, Context: context}
				switch family {
				case "external":
					target = id(4)
				case "declaration":
					target = id(0)
				case "fragment":
					q.Text = string([]rune(name)[1:])
				case "negative":
					q.Text += "Absent"
				}
				result, _, err := view.SearchWith(ctx, q, Selection{}, false)
				if err != nil {
					t.Fatal(err)
				}
				oracle, _, err := view.SearchWith(ctx, q, Selection{Engines: []Engine{Scan}}, false)
				if err != nil || !reflect.DeepEqual(oracle, result) {
					t.Fatalf("parity %s %v", name, err)
				}
				if family == "negative" {
					if result.Total != 0 {
						t.Fatal("negative returned matches")
					}
					continue
				}
				if result.Total != 5 {
					t.Fatal("candidate loss", name, result.Total)
				}
				for rank, hit := range result.Hits {
					if hit.Namespace != "public" {
						t.Fatal("scope leak")
					}
					if target == hit.ID {
						if rank == 0 {
							top++
						}
						reciprocal += 1 / float64(rank+1)
					}
				}
				if profile == 0 && result.Hits[0].ID != name+"/0" {
					t.Fatal("default tie changed")
				}
			}
			if top != wantFirst[fi][profile] {
				t.Errorf("%s profile %d top-one %d", family, profile, top)
			}
			t.Logf("%s profile %d first %d/%d MRR %.3f", family, profile, top, len(names), reciprocal/float64(len(names)))
		}
	}
	q := Query{Text: names[0], Select: []string{"role"}, Context: policies[2]}
	if _, _, err = view.SearchWith(ctx, q, Selection{}, false); err == nil {
		t.Fatal("context allowed hidden projection")
	}
}
