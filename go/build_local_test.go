//go:build indicis_local

package indicis

import (
	"slices"
	"testing"
)

func TestBuildCapabilities(t *testing.T) {
	caps, err := BuildCapabilities()
	if err != nil || !slices.Contains(caps, "durable") {
		t.Fatalf("modules %v: %v", caps, err)
	}
}
