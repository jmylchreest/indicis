// SPDX-License-Identifier: MIT
package search

import (
	"errors"
	"testing"
)

func TestIdentifierEquality(t *testing.T) {
	_, spec, _ := compactSite(t, 1)
	docs := []Doc{
		{ID: "a", Title: "HTTPServer2File", Meta: map[string]string{"kind": "type", "file": "a.go"}},
		{ID: "b", Title: "HTTPServer2File", Meta: map[string]string{"kind": "func", "file": "b.go"}},
		{ID: "c", Title: "HTTPServer2File", Meta: map[string]string{"kind": "func", "file": ""}},
		{ID: "d", Title: "HTTPServer2File", Meta: map[string]string{"kind": "func"}},
	}
	spec.Equality = []string{"kind", "file"}
	if _, err := BuildCollection([]Doc{{ID: "a", Meta: map[string]string{"kind": "\xff"}}}, mapWriter{}, BuildOptions{}, spec); !errors.Is(err, ErrInvalid) {
		t.Fatal(err)
	}
	for _, version := range []string{"v2", "v3", "v3-external"} {
		files := mapWriter{}
		opts := BuildOptions{AnalyserID: IdentifierID}
		var err error
		if version == "v2" {
			_, err = BuildCollection(docs, files, opts, spec)
		} else {
			var compact CompactOptions
			if version == "v3-external" {
				compact.InlineBytes = 1
				opts.AnalyserID = "identifier"
			}
			_, err = BuildCompact(docs, files, opts, spec, compact)
		}
		if err != nil {
			t.Fatal(version, err)
		}
		for _, mode := range []string{"lazy", "eager", "budgeted"} {
			var r *Reader
			switch mode {
			case "lazy":
				r, err = OpenLazy(files.fsys())
			case "eager":
				r, err = OpenWithMode(files.fsys(), "manifest.json", Eager)
			case "budgeted":
				r, err = OpenBudgeted(files.fsys(), "manifest.json", 1024)
			}
			if err != nil {
				t.Fatal(version, mode, err)
			}
			for _, plan := range []string{"default", "boost", "mixed"} {
				all, err := r.Query("server", 0, plan)
				if err != nil || len(all) != 4 || all[0].ID != "a" {
					t.Fatal(version, mode, plan, all, err)
				}
				got, err := r.QueryEqual("HTTPServer2File", 1, plan, map[string]string{"kind": "func", "file": ""})
				if err != nil || len(got) != 1 || got[0].ID != "c" {
					t.Fatal(version, mode, plan, got, err)
				}
				if plan == "mixed" && got[0].Score != 2.0/61 {
					t.Fatal("expected rank one in both inputs", got)
				}
				same, err := r.QueryEqual("server", 1, plan, map[string]string{"file": "b.go"})
				if err != nil || len(same) != 1 || same[0].ID != "b" || same[0].Score != all[0].Score {
					t.Fatal(same, err)
				}
				none, err := r.QueryEqual("server", 0, plan, map[string]string{"kind": "FUNC"})
				if err != nil || len(none) != 0 {
					t.Fatal(none, err)
				}
			}
			for _, invalid := range []map[string]string{nil, {}, {"unknown": "x"}, {"file": "\xff"}} {
				if _, err = r.QueryEqual("server", 1, "mixed", invalid); !errors.Is(err, ErrInvalid) {
					t.Fatal(invalid, err)
				}
			}
			r.Close()
		}
	}
}
