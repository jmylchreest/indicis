//go:build indicis_local

package indicis

import (
	"context"
	"errors"
	"io"
	"testing"
)

func TestRejectAliasedKeys(t *testing.T) {
	ctx := context.Background()
	for _, mode := range []string{"bulk", "pipeline", "range"} {
		t.Run(mode, func(t *testing.T) {
			client := NativeClient{}
			dir := t.TempDir()
			good := Record{Namespace: "�", ID: "�", Text: "original"}
			sent := false
			_, err := client.ImportStream(ctx, dir, t.TempDir(), func() (Record, error) {
				if sent {
					return Record{}, io.EOF
				}
				sent = true
				return good, nil
			})
			if err != nil {
				t.Fatal(err)
			}
			var w *BulkWriter
			var db *Database
			if mode != "range" {
				db, err = OpenWriter(ctx, dir)
				if err != nil {
					t.Fatal(err)
				}
				defer db.Close()
				if mode == "bulk" {
					w, err = db.BulkWriter(1, BulkOptions{Records: 2})
				} else {
					w, err = db.PipelinedBulkWriter(ctx, 1, BulkOptions{Records: 2})
				}
				if err != nil {
					t.Fatal(err)
				}
				if err = w.Delete(ctx, Key{Namespace: "n", ID: "pending"}); err != nil {
					t.Fatal(err)
				}
			}
			bad := string([]byte{255})
			for _, key := range []Key{{Namespace: bad, ID: "�"}, {Namespace: "�", ID: bad}} {
				row := Record{Namespace: key.Namespace, ID: key.ID, Text: "alias"}
				for _, upsert := range []bool{true, false} {
					if w == nil {
						c := Changes{Records: []Record{row}}
						if !upsert {
							c = Changes{Delete: []Key{key}}
						}
						_, err = CommitRanges(ctx, dir, 1, c)
					} else if upsert {
						err = w.Upsert(ctx, row)
					} else {
						err = w.Delete(ctx, key)
					}
					if !errors.Is(err, ErrInvalid) {
						t.Fatal(key, upsert, err)
					}
					if w != nil && (w.Generation() != 1 || len(w.pending.Delete) != 1 || len(w.pending.Records) != 0) {
						t.Fatal("pending batch changed")
					}
				}
			}
			if w != nil {
				if err = w.Discard(); err != nil {
					t.Fatal(err)
				}
				db.Close()
			}
			count := 0
			_, err = WalkRecords(ctx, dir, 1, func(r Record) error {
				count++
				if r.Text != "original" || r.ID != good.ID || r.Namespace != good.Namespace {
					t.Fatal(r)
				}
				return nil
			})
			if err != nil || count != 1 {
				t.Fatal(err, count)
			}
			if gen, e := RecoverRanges(ctx, dir); e != nil || gen != 1 {
				t.Fatal(gen, e)
			}
		})
	}
}
