//go:build !indicis_no_native && !android && !ios

package native

import _ "embed"

//go:embed lib/linux_arm64.gz
var library []byte
