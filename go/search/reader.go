package search

import (
	"fmt"
	"io/fs"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// OpenMode controls when a static reader performs I/O.
type OpenMode uint8

const (
	// Eager loads all postings and result cards during open.
	Eager OpenMode = iota
	// Lazy defers reads until a query requires the data.
	Lazy
)

// Reader queries either a Rust snapshot or a caller-owned filesystem.
type Reader struct {
	base *Index
}

// OpenLazy opens manifest.json on a trusted filesystem.
func OpenLazy(fsys fs.FS) (*Reader, error) { return OpenLazyManifest(fsys, "manifest.json") }

// OpenLazyManifest opens a named publication without reading any result cards.
func OpenLazyManifest(fsys fs.FS, name string) (*Reader, error) {
	return OpenWithMode(fsys, name, Lazy)
}

// OpenWithMode opens a named publication. Use "manifest.json" for the default.
// Lazy searches use query-local caches. The filesystem may cache immutable
// objects across searches.
func OpenWithMode(fsys fs.FS, name string, mode OpenMode) (*Reader, error) {
	if mode != Eager && mode != Lazy {
		return nil, fmt.Errorf("%w: unknown open mode", ErrInvalid)
	}
	return openReader(name, mode, objects{}, fsys)
}

func openReader(name string, mode OpenMode, files objects, fsys fs.FS) (*Reader, error) {
	ix := &Index{name: name, files: files}
	get := func(path string) ([]byte, error) {
		if data, ok := files[path]; ok {
			return data, nil
		}
		if fsys == nil {
			return nil, fs.ErrNotExist
		}
		data, err := readObject(fsys, path)
		if err == nil && (path == name || mode == Eager) {
			files[path] = data
		}
		return data, err
	}
	reader, err := native.Open(name, mode == Eager, get)
	if err != nil {
		return nil, err
	}
	ix.reader = reader
	ix.count = reader.Count
	return &Reader{base: ix}, nil
}

// Close releases the shared reader. Active native calls retain their snapshot.
func (r *Reader) Close() {
	if r != nil {
		r.base.Close()
	}
}

// PostingFiles resolves posting paths without reading any shards.
func (r *Reader) PostingFiles(query string) ([]string, error) {
	return r.PostingFilesForPlan(query, "default")
}

// PostingFilesForPlan resolves the selected plan's posting paths without fetching shards.
func (r *Reader) PostingFilesForPlan(query, plan string) ([]string, error) {
	return r.base.reader.PostingFiles(query, plan, r.base.files[r.base.name])
}

// ErrInvalid indicates malformed input or index data.
var ErrInvalid = native.ErrInvalid

// ErrClosed indicates that a shared resource has been closed.
var ErrClosed = native.ErrClosed

// ErrUnavailable indicates a native runtime or data availability failure.
var ErrUnavailable = native.ErrUnavailable

// ErrLimit indicates that a query or its results exceeded a Rust resource budget.
var ErrLimit = native.ErrLimit

// Search queries the snapshot. Lazy readers read only the objects needed for this query.
func (r *Reader) Search(query string, limit int) ([]Result, error) {
	return r.Query(query, limit, "default")
}

// Query searches a named publication plan. Version 1 has only "default".
func (ix *Index) Query(query string, limit int, plan string) ([]Result, error) {
	return (&Reader{base: ix}).Query(query, limit, plan)
}

// Query searches a named publication plan. A non-positive limit returns all hits.
func (r *Reader) Query(query string, limit int, plan string) ([]Result, error) {
	return r.query(query, limit, plan, nil)
}

// QueryEqual requires exact matches on all supplied indexed metadata keys.
// Empty predicates and unknown fields are invalid. Missing values never match.
func (r *Reader) QueryEqual(query string, limit int, plan string, equality map[string]string) ([]Result, error) {
	if len(equality) == 0 || len(equality) > 32 {
		return nil, ErrInvalid
	}
	for k, v := range equality {
		if !utf8.ValidString(k) || !utf8.ValidString(v) {
			return nil, ErrInvalid
		}
	}
	return r.query(query, limit, plan, equality)
}

// QueryEqual applies the same pre-ranking predicates as Reader.QueryEqual.
func (ix *Index) QueryEqual(query string, limit int, plan string, equality map[string]string) ([]Result, error) {
	return (&Reader{base: ix}).QueryEqual(query, limit, plan, equality)
}

func validateQuery(query string) error {
	if len(query) > 4096 {
		return ErrLimit
	}
	if !utf8.ValidString(query) {
		return ErrInvalid
	}
	return nil
}

func (r *Reader) query(query string, limit int, plan string, equality map[string]string) ([]Result, error) {
	ix := r.base
	if ix.reader.Closed() {
		return nil, ErrClosed
	}
	if err := validateQuery(query); err != nil {
		return nil, err
	}
	var terms []string
	if ix.custom != nil {
		tokens := ix.custom(query)
		if len(tokens) > 64 {
			return nil, ErrLimit
		}
		for _, term := range tokens {
			if len(term) > 512 || utf8.RuneCountInString(term) > 128 {
				return nil, ErrLimit
			}
			if !utf8.ValidString(term) {
				return nil, ErrInvalid
			}
		}
		terms = append([]string{}, tokens...)
	}
	return results(native.Search[Result](ix.reader, query, limit, terms, plan, equality))
}

func results(hits []native.Hit[Result], err error) ([]Result, error) {
	if err != nil {
		return nil, err
	}
	out := make([]Result, len(hits))
	for i, hit := range hits {
		out[i] = hit.Card
		out[i].ID = hit.ID
		out[i].Score = hit.Score
	}
	return out, nil
}
