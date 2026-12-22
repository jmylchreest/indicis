//go:build indicis_no_native || android || ios || !(((linux || darwin) && (amd64 || arm64)) || (windows && amd64))

package native

import (
	"fmt"
	"runtime"
)

func loadNative() (*nativeABI, error) {
	return nil, fmt.Errorf("%w: embedded runtime disabled or unsupported on %s/%s", ErrUnavailable, runtime.GOOS, runtime.GOARCH)
}
