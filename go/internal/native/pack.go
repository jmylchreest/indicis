package native

import (
	"context"
	"io"
	"strconv"
	"strings"
)

// ReadPacked confines the host reader to this synchronous exchange.
func ReadPacked(ctx context.Context, source io.ReaderAt, size int64, request, out any) error {
	get := func(key string) ([]byte, error) {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		left, right, ok := strings.Cut(key, "/")
		offset, e := strconv.ParseInt(left, 10, 64)
		length, e2 := strconv.Atoi(right)
		if !ok || e != nil || e2 != nil || length <= 0 || length > 1<<20 || offset < 0 || offset > size-int64(length) {
			return nil, ErrInvalid
		}
		data := make([]byte, length)
		n, err := source.ReadAt(data, offset)
		if n != length || err != nil && err != io.EOF {
			clear(data)
			if err == nil {
				err = io.ErrUnexpectedEOF
			}
			return nil, err
		}
		return data, nil
	}
	err := call(request, &host{sensitive: true, Get: get, Allow: func([]byte) bool { return ctx.Err() != nil }}, out)
	if ctx.Err() != nil {
		return ctx.Err()
	}
	return err
}
