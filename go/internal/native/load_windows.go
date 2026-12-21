package native

import (
	"crypto/sha256"
	"fmt"
	"os"
	"path/filepath"
	"syscall"
)

// Windows keeps loaded DLLs locked. Reuse a content-addressed copy in the
// user's cache and verify its bytes before loading it by absolute path.
func loadEmbedded(data []byte) (uintptr, error) {
	base, err := os.UserCacheDir()
	if err != nil {
		return 0, err
	}
	dir := filepath.Join(base, "indicis")
	if err = os.MkdirAll(dir, 0700); err != nil {
		return 0, err
	}
	digest := sha256.Sum256(data)
	path := filepath.Join(dir, fmt.Sprintf("%x.dll", digest))
	if _, err = os.Stat(path); os.IsNotExist(err) {
		f, e := os.CreateTemp(dir, "*.dll")
		if e != nil {
			return 0, e
		}
		defer os.Remove(f.Name())
		_, e = f.Write(data)
		closeErr := f.Close()
		if e != nil {
			return 0, e
		}
		if closeErr != nil {
			return 0, closeErr
		}
		// Another process may have installed the same DLL.
		_ = os.Rename(f.Name(), path)
	}
	b, err := os.ReadFile(path)
	if err != nil {
		return 0, err
	}
	if sha256.Sum256(b) != digest {
		return 0, fmt.Errorf("invalid cached indicis library")
	}
	h, err := syscall.LoadLibrary(path)
	return uintptr(h), err
}
func symbol(h uintptr, name string) (uintptr, error) {
	return syscall.GetProcAddress(syscall.Handle(h), name)
}
func unload(h uintptr) { _ = syscall.FreeLibrary(syscall.Handle(h)) }
