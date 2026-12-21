// Run with the overlay in docs/benchmarks/context.md.
package indicis

import (
	"archive/tar"
	"bytes"
	"context"
	"crypto/sha256"
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"io"
	"os"
	"os/exec"
	"path"
	"reflect"
	"strings"
	"testing"
)

type definition struct{ file, owner, name, role string }

func aideMethods(t *testing.T) ([]Record, map[string]definition, map[string]string) {
	t.Helper()
	const revision = "15d64a1c76fdd99f301a86835cd9254f77e5f625"
	source, err := exec.Command("git", "-C", os.Getenv("AIDE_ROOT"), "archive", revision, "--", "*.go").Output()
	if err != nil {
		t.Fatal(err)
	}
	stream := tar.NewReader(bytes.NewReader(source))
	var rows []Record
	defs := map[string]definition{}
	origins := map[string]string{}
	for {
		entry, err := stream.Next()
		if err == io.EOF {
			break
		}
		if err != nil {
			t.Fatal(err)
		}
		if !entry.FileInfo().Mode().IsRegular() || !strings.HasSuffix(entry.Name, ".go") {
			continue
		}
		set := token.NewFileSet()
		file, err := parser.ParseFile(set, entry.Name, stream, 0)
		if err != nil {
			t.Fatal(err)
		}
		add := func(owner string, name *ast.Ident, role string) {
			// Opaque IDs prevent lexical file order from resolving the ties.
			id := fmt.Sprintf("%x", sha256.Sum256([]byte(fmt.Sprintf("%s:%d", entry.Name, set.Position(name.Pos()).Offset))))
			defs[id] = definition{entry.Name, owner, name.Name, role}
			rows = append(rows, Record{ID: id, Namespace: "methods", Text: name.Name, Fields: map[string]string{"role": role, "file": entry.Name, "package": path.Dir(entry.Name)}})
			if name.Name == "Stats" {
				origins[owner] = entry.Name
			}
		}
		for _, decl := range file.Decls {
			switch d := decl.(type) {
			case *ast.FuncDecl:
				if d.Recv == nil {
					continue
				}
				recv := d.Recv.List[0].Type
				if ptr, ok := recv.(*ast.StarExpr); ok {
					recv = ptr.X
				}
				typ, ok := recv.(*ast.Ident)
				if !ok {
					continue
				}
				role := "implementation"
				if strings.Contains(strings.ToLower(typ.Name), "mock") {
					role = "mock"
				}
				add(typ.Name, d.Name, role)
			case *ast.GenDecl:
				for _, spec := range d.Specs {
					typ, ok := spec.(*ast.TypeSpec)
					if !ok {
						continue
					}
					iface, ok := typ.Type.(*ast.InterfaceType)
					if !ok {
						continue
					}
					for _, method := range iface.Methods.List {
						for _, name := range method.Names {
							add(typ.Name.Name, name, "declaration")
						}
					}
				}
			}
		}
	}
	return rows, defs, origins
}

func TestAIDEScopes(t *testing.T) {
	rows, defs, origins := aideMethods(t)
	ctx := context.Background()
	c := NativeClient{}
	r, err := c.Open(ctx, rows)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if err = r.Configure(ctx, ResidentOptions{Engines: []Engine{Trigram}, Budget: 64 << 20}); err != nil {
		t.Fatal(err)
	}
	names := []string{"GetSymbol", "DeleteSymbol", "SearchSymbols", "GetFileSymbols", "GetContainingSymbol", "GetFileInfo", "ListAllFileInfo", "ClearFile", "IndexFileBatch", "SearchReferences", "GetFileReferences", "ClearFileReferences"}
	// Judge metadata is used only after retrieval.
	judges := []definition{
		{file: "aide/pkg/store/code.go", owner: "CodeStore", role: "implementation"},
		{file: "aide/pkg/store/interfaces.go", owner: "CodeIndexStore", role: "declaration"},
		{file: "aide/cmd/aide/cmd_mcp_survey_test.go", owner: "mockCodeIndexStore", role: "mock"},
	}
	t.Logf("%d method records", len(rows))
	eq := func(field, value string) any { return map[string]any{"eq": []string{field, value}} }
	for _, scope := range []string{"repository", "package", "file"} {
		for _, boost := range []bool{false, true} {
			var wins, drops, eligible [3]int
			var rr [3]float64
			for _, anchor := range []string{"CodeStore", "CodeIndexStore", "mockCodeIndexStore"} {
				active := origins[anchor]
				if active == "" {
					t.Fatal("missing Stats anchor", anchor)
				}
				for _, name := range names {
					q := Query{Text: name, Limit: 100}
					switch scope {
					case "file":
						q.Filter = eq("file", active)
					case "package":
						q.Filter = eq("package", path.Dir(active))
					}
					if boost {
						q.Context = map[string]any{"preferences": []any{map[string]any{"filter": eq("role", "implementation"), "weight": 0.25}}}
					}
					got, _, err := r.SearchWith(ctx, q, Selection{}, false)
					if err != nil {
						t.Fatal(err)
					}
					oracle, _, err := r.SearchWith(ctx, q, Selection{Engines: []Engine{Scan}}, false)
					if err != nil || !reflect.DeepEqual(got, oracle) {
						t.Fatal("scan mismatch", scope, name, err)
					}
					q.Context = nil
					baseline, _, err := r.SearchWith(ctx, q, Selection{}, false)
					if err != nil {
						t.Fatal(err)
					}
					if got.Total != baseline.Total || got.Total != len(got.Hits) {
						t.Fatal("unexpected candidate count", scope, name)
					}
					ids := make(map[string]bool)
					for _, h := range baseline.Hits {
						ids[h.ID] = true
					}
					for _, h := range got.Hits {
						if !ids[h.ID] {
							t.Fatal("candidate mismatch", scope, name)
						}
						delete(ids, h.ID)
						d := defs[h.ID]
						if scope == "file" && d.file != active || scope == "package" && path.Dir(d.file) != path.Dir(active) {
							t.Fatal("scope leak")
						}
					}
					for j, target := range judges {
						if scope == "file" && target.file != active || scope == "package" && path.Dir(target.file) != path.Dir(active) {
							continue
						}
						eligible[j]++
						target.name = name
						rank, prior := 101, 101
						for k, h := range got.Hits {
							if defs[h.ID] == target {
								rank = k + 1
							}
						}
						for k, h := range baseline.Hits {
							if defs[h.ID] == target {
								prior = k + 1
							}
						}
						if prior == 101 || rank == 101 {
							t.Fatal("missing eligible target", name, target)
						}
						if rank == 1 {
							wins[j]++
						}
						if rank > prior {
							drops[j]++
						}
						if rank <= 10 {
							rr[j] += 1 / float64(rank)
						}
					}
				}
			}
			for j, target := range judges {
				if eligible[j] == 0 {
					t.Fatal("missing judgments")
				}
				t.Logf("%s boost=%t %s %d/%d MRR@10=%.3f drops=%d", scope, boost, target.role, wins[j], eligible[j], rr[j]/float64(eligible[j]), drops[j])
			}
		}
	}
}
