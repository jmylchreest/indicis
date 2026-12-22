// SPDX-License-Identifier: MIT

// Package browser supplies the matching Apache-2.0 static search ES module.
// For lazy engine loading, use the separate github.com/jmylchreest/indicis/embed/go module.
// Only publishers that import this package embed the script. The source is
// adapted from Colophon (https://github.com/jmylchreest/colophon).
package browser

import _ "embed"

//go:generate bun ../../../js/build.ts

//go:embed search.js
var module string

// Bytes returns a fresh copy of the ES module for a static asset writer.
// Distribute the accompanying Apache-2.0 licence (go/search/LICENSE).
func Bytes() []byte {
	return []byte(module)
}
