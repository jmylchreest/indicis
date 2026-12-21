//go:build !indicis_no_native && !android && !ios && (linux || darwin) && (amd64 || arm64)

package native

import (
	"os"
	"path/filepath"

	"github.com/ebitengine/purego"
)

func loadEmbedded(data []byte) (uintptr, error) {
	base, err := filepath.Abs(os.TempDir())
	if err != nil {
		return 0, err
	}
	dir, err := os.MkdirTemp(base, "indicis-")
	if err != nil {
		return 0, err
	}
	defer os.Remove(dir)
	path := filepath.Join(dir, "libindicis.so")
	defer os.Remove(path)
	if err = os.WriteFile(path, data, 0600); err != nil {
		return 0, err
	}
	// The loader retains the mapped inode after unlink. Never search by library name.
	return purego.Dlopen(path, purego.RTLD_NOW|purego.RTLD_LOCAL)
}

func symbol(h uintptr, name string) (uintptr, error) { return purego.Dlsym(h, name) }
func unload(h uintptr)                               { _ = purego.Dlclose(h) }
