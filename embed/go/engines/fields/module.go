// Package fields embeds just the fields module.
package fields

import (
	_ "embed"
	assets "github.com/jmylchreest/indicis/embed/go"
)

//go:embed fields.js
var source string

// Module links the optional browser dependency.
var Module = assets.Module{ID: "fields-v1", Source: source}
