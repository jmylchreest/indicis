//go:build !indicis_no_native && !android && !ios && (((linux || darwin) && (amd64 || arm64)) || (windows && amd64))

package native

import (
	"errors"
	"io/fs"
	"testing"
)

func TestNativeLoadFailure(t *testing.T) {
	for _, cause := range []error{fs.ErrNotExist, fs.ErrPermission} {
		abi, err := loadRuntime(func(data []byte) (uintptr, error) {
			if len(data) == 0 {
				t.Fatal("empty library")
			}
			return 0, cause
		})
		if abi != nil || !errors.Is(err, ErrUnavailable) || !errors.Is(err, cause) {
			t.Fatalf("load: %v %v", abi, err)
		}
	}
}
