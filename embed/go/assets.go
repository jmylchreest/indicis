// Package assets supplies portable Indicis browser modules without a native runtime.
package assets

import (
	_ "embed"
	"encoding/json"
	"fmt"
)

//go:embed search.js
var standalone string

//go:embed reader.js
var reader string

//go:embed scorer.js
var scorer string

//go:embed LICENSE
var license string

// Module identifies an optional embedded dependency.
type Module struct {
	ID, Source string
}

// Bundle is a set of files to publish in one directory.
type Bundle map[string]string

// Standalone returns the self-contained search.js and its licence.
// Publish both files together. No other JavaScript modules are needed.
func Standalone() Bundle {
	return Bundle{"search.js": standalone, "LICENSE": license}
}

// Files resolves the shared dependencies of explicitly linked modules.
func Files(modules ...Module) Bundle {
	files := Bundle{"reader.js": reader, "scorer.js": scorer, "LICENSE": license}
	for _, m := range modules {
		switch m.ID {
		case "unicode":
			files["unicode.js"] = m.Source
		case "bm25-v1":
			files["bm25.js"] = m.Source
		case "fields-v1":
			files["fields.js"] = m.Source
		}
	}
	return files
}

// FromManifests selects the union of engine and analyser modules used by
// publishers. Pass a typed Go manifest, json.RawMessage or decoded JSON.
// Reader validation remains authoritative for posting and ranking semantics.
func FromManifests(available []Module, manifests ...any) (Bundle, error) {
	if len(manifests) == 0 {
		return nil, fmt.Errorf("expected a manifest")
	}
	needed := map[string]bool{}
	for _, value := range manifests {
		raw, err := json.Marshal(value)
		if err != nil {
			return nil, err
		}
		var m struct {
			V                int
			Analyzer, Engine string
			Engines          map[string]struct{ Type string }
		}
		if err := json.Unmarshal(raw, &m); err != nil {
			return nil, err
		}
		switch m.V {
		case 1, 4:
			if m.Engine != "" && m.Engine != "bm25-v1" {
				return nil, fmt.Errorf("unsupported engine %q", m.Engine)
			}
			needed["bm25-v1"] = true
		case 2, 3, 5:
			if len(m.Engines) == 0 {
				return nil, fmt.Errorf("missing engines")
			}
			for _, spec := range m.Engines {
				if m.V == 3 || m.V == 5 {
					spec.Type += "-v1"
				}
				if spec.Type != "bm25-v1" && spec.Type != "fields-v1" {
					return nil, fmt.Errorf("unsupported engine %q", spec.Type)
				}
				needed[spec.Type] = true
			}
		default:
			return nil, fmt.Errorf("unsupported version %d", m.V)
		}
		if m.V == 3 || m.V == 5 {
			m.Analyzer = map[string]string{"simple": "simple-1", "identifier": "identifier-1", "unicode": "simple-2", "unicode-full": "simple-2-full"}[m.Analyzer]
		}
		switch m.Analyzer {
		case "simple-1", "identifier-1":
		case "simple-2", "simple-2-full":
			needed["unicode"] = true
		default:
			return nil, fmt.Errorf("unsupported analyzer %q", m.Analyzer)
		}
	}
	var modules []Module
	for _, m := range available {
		if needed[m.ID] {
			modules = append(modules, m)
			delete(needed, m.ID)
		}
	}
	for id := range needed {
		return nil, fmt.Errorf("module %q is not linked", id)
	}
	return Files(modules...), nil
}
