// Package bm25 embeds just the bm25 module.
package bm25

import (
	_ "embed"
	assets "github.com/jmylchreest/indicis/embed/go"
)

//go:embed bm25.js
var source string

// Module links the optional browser dependency.
var Module = assets.Module{ID: "bm25-v1", Source: source}
