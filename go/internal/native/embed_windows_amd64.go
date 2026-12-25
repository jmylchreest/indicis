//go:build !indicis_no_native && !android && !ios

package native

import lib "github.com/jmylchreest/indicis-go/lib/windows_amd64"

var library = lib.Library
