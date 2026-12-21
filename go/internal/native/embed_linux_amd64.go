package native

import _ "embed"

//go:embed lib/linux_amd64.gz
var library []byte
