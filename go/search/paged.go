package search

import (
	"bytes"
	"encoding/json"
	"io"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// BuildPaged publishes a v4 index from a stream ending in io.EOF.
// Use a private scratch directory, a writer accepting identical repeated
// objects and OpenLazy for queries. Passages expose the full public body.
func BuildPaged(next func() (Doc, error), scratch string, dst Writer, opts BuildOptions) error {
	if next == nil || dst == nil || scratch == "" || opts.Analyser != nil || opts.SkipOversizedPassages {
		return ErrInvalid
	}
	return publishStream(func() (PagedDocument, error) {
		d, err := next()
		return PagedDocument{Doc: d}, err
	}, scratch, dst.Put, opts.withDefaults(), publicationSpec{})
}

// PagedDocument provides one document and its public custom fields. Fields
// must contain each custom field name exactly once, including empty values.
type PagedDocument struct {
	Doc
	Fields map[string]string
}

// BuildPagedCollection publishes a v5 collection with shared paged projections.
// Return io.EOF to finish. Use a private scratch directory and an idempotent
// writer. The manifest is written last. Leave Field.Text nil and provide custom
// fields with each document. Equality columns are unsupported. InlineBytes
// has no effect since all physical indexes are paged. Each encoded document
// and its fields must fit within 16 MiB. Use OpenLazy for queries.
func BuildPagedCollection(next func() (PagedDocument, error), scratch string, dst Writer, opts BuildOptions, collection Collection, compact CompactOptions) (*Manifest, error) {
	if next == nil || dst == nil || scratch == "" || len(collection.Equality) != 0 {
		return nil, ErrInvalid
	}
	for _, engine := range collection.Engines {
		for _, field := range engine.Fields {
			if field.Text != nil {
				return nil, ErrInvalid
			}
		}
	}
	opts = opts.withDefaults()
	spec, err := collectionSpec(nil, opts, collection, &compact)
	if err != nil {
		return nil, err
	}
	var m Manifest
	if err = publishStream(next, scratch, m.capture(opts.ManifestName, dst), opts, spec); err != nil {
		return nil, err
	}
	return &m, nil
}

func publishStream(next func() (PagedDocument, error), scratch string, put func(string, []byte) error, opts BuildOptions, spec publicationSpec) error {
	p, err := nativePublication(nil, opts, nil)
	if err != nil {
		return err
	}
	p.AllowLarge = spec.collection != nil
	// The callback consumes its frame before requesting the next document.
	// These bytes are never embedded in HTML. Escaping markup here can push
	// an otherwise small input over the native transport limit.
	var buf bytes.Buffer
	encoder := json.NewEncoder(&buf)
	encoder.SetEscapeHTML(false)
	return native.PublishPaged(p, scratch, spec.collection, spec.compact, func(_ string) ([]byte, error) {
		d, err := next()
		if err == io.EOF {
			return []byte("null"), nil
		}
		if err != nil {
			return nil, err
		}
		if err = validateDocument(d.Doc, opts); err != nil {
			return nil, err
		}
		var frame any = native.Document(d.Doc)
		size := len(d.Body) + len(d.Title) + len(d.ID) + len(d.URL)
		for k, v := range d.Meta {
			size += len(k) + len(v)
		}
		if size > maxObject {
			return nil, ErrLimit
		}
		if spec.collection != nil {
			for k, v := range d.Fields {
				if !utf8.ValidString(k) || !utf8.ValidString(v) {
					return nil, ErrInvalid
				}
				size += len(k) + len(v)
				if size > maxObject {
					return nil, ErrLimit
				}
			}
			if d.Fields == nil {
				d.Fields = map[string]string{}
			}
			frame = [2]any{frame, d.Fields}
		}
		buf.Reset()
		if err = encoder.Encode(frame); err != nil {
			return nil, err
		}
		raw := buf.Bytes()[:buf.Len()-1] // Omit the encoder's trailing newline.
		if len(raw) > maxObject {
			return nil, ErrLimit
		}
		return raw, nil
	}, put)
}
