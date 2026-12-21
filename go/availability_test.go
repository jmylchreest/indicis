//go:build indicis_test_unavailable || indicis_no_native || (windows && arm64)

package indicis

import (
	"context"
	"errors"
	"testing"
)

func TestNativeAvailability(t *testing.T) {
	err := NativeAvailable()
	if !errors.Is(err, ErrUnavailable) {
		t.Fatalf("probe: %v", err)
	}
	ctx := context.Background()
	c := NativeClient{}
	rows := []Record{{Namespace: "aide", ID: "1", Text: "example"}}
	if index, err := c.Open(ctx, rows); index != nil || !errors.Is(err, ErrUnavailable) {
		t.Fatalf("open: %v %v", index, err)
	}
	if results, err := c.Search(ctx, rows, Query{Text: "example"}); results != nil || !errors.Is(err, ErrUnavailable) {
		t.Fatalf("search: %v %v", results, err)
	}
}
