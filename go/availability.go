package indicis

import "github.com/jmylchreest/indicis/go/internal/native"

// NativeAvailable loads the embedded runtime without opening a collection.
// The first load result is cached for the process lifetime. Hosts can use
// errors.Is(err, ErrUnavailable) to select their own fallback.
func NativeAvailable() error { return native.Available() }
