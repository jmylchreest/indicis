// Package engines links every supported browser module for unknown inputs.
package engines

import (
	assets "github.com/jmylchreest/indicis/embed/go"
	"github.com/jmylchreest/indicis/embed/go/engines/bm25"
	"github.com/jmylchreest/indicis/embed/go/engines/fields"
	"github.com/jmylchreest/indicis/embed/go/unicode"
)

// All includes every engine and analyser supported by this distribution.
var All = []assets.Module{bm25.Module, fields.Module, unicode.Module}
