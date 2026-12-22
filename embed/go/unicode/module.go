// Package unicode embeds just the unicode module.
package unicode

import (
	_ "embed"
	assets "github.com/jmylchreest/indicis/embed/go"
)

//go:embed unicode.js
var source string

// Module links the optional browser dependency.
var Module = assets.Module{ID: "unicode", Source: source}
