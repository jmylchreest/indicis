//go:build !indicis_no_native && !android && !ios

package native

import _ "embed"

//go:embed lib/windows_amd64.gz
var library []byte
