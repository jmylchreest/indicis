package indicis

import "github.com/jmylchreest/indicis/go/internal/native"

// Blobs holds opaque stored fields. A present nil slice encodes an empty byte
// value. Use Record.Nulls for explicit nulls and omit missing fields.
type Blobs = native.Blobs

func detachBlobs(records []Record) ([]Record, []native.BlobRow) {
	var rows []native.BlobRow
	for i, r := range records {
		if len(r.Blobs) == 0 {
			continue
		}
		if len(rows) == 0 {
			records = append([]Record(nil), records...)
		}
		rows = append(rows, native.BlobRow{Index: i, Fields: r.Blobs})
		records[i].Blobs = nil
	}
	return records, rows
}

func (c Changes) frame() native.Frame {
	records, rows := detachBlobs(c.Records)
	c.Records = records
	return native.Frame{Metadata: c, Rows: rows}
}

func (r dbRequest) frame() native.Frame {
	var rows []native.BlobRow
	switch c := r.Changes.(type) {
	case *Changes:
		changes := c.frame()
		r.Changes, rows = changes.Metadata, changes.Rows
	case *bulkChanges:
		rows = c.blobs
	default:
		r.Records, rows = detachBlobs(r.Records)
	}
	return native.Frame{Metadata: r, Rows: rows}
}
