package indicis

import (
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"slices"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// KeyAccess grants access to an explicit set of execution keys. An empty
// list grants nothing. Keep the slice immutable for the duration of a call.
type KeyAccess struct {
	Revision string
	Allow    []Key
}

func (p KeyAccess) bind(scope string) (string, *native.Access, error) {
	if scope == "" || len(scope) > 1024 || !utf8.ValidString(scope) || p.Revision == "" || !utf8.ValidString(p.Revision) {
		return "", nil, ErrInvalid
	}
	keys := make(native.Access)
	for _, key := range p.Allow {
		if !key.validText() || key.ID == "" || key.Namespace == "" {
			return "", nil, ErrInvalid
		}
		keys[key.Namespace] = append(keys[key.Namespace], key.ID)
	}
	for ns, ids := range keys {
		slices.Sort(ids)
		keys[ns] = slices.Compact(ids)
	}
	// Include membership as well as the host revision so a missed revision
	// increment cannot accidentally continue a page under a different policy.
	h := sha256.New()
	if err := json.NewEncoder(h).Encode([]any{scope, p.Revision, keys}); err != nil {
		return "", nil, ErrInvalid
	}
	return fmt.Sprintf("key-access-v1/%x", h.Sum(nil)), &keys, nil
}
