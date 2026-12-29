//go:build indicis_local

package indicis

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"os/exec"
	"slices"
	"testing"
)

func TestBuildCapabilities(t *testing.T) {
	caps, err := BuildCapabilities()
	if err != nil || !slices.Contains(caps, "durable") {
		t.Fatalf("modules %v: %v", caps, err)
	}
}

func TestWriterCodec(t *testing.T) {
	ctx := context.Background()
	caps, err := BuildCapabilities()
	if err != nil {
		t.Fatal(err)
	}
	if os.Getenv("INDICIS_REQUIRE_RANKED") == "1" && (!slices.Contains(caps, "lz4") || !slices.Contains(caps, "gzip")) {
		t.Fatalf("ranked modules required, got %v", caps)
	}
	for _, codec := range []RankedCodec{CodecRaw, CodecLZ4, CodecGzip, "unknown"} {
		t.Run(string(codec), func(t *testing.T) {
			path := t.TempDir()
			writer, err := (NativeClient{}).CreateWriterWithCodec(ctx, path, codec)
			if codec != CodecRaw && !slices.Contains(caps, string(codec)) {
				want := ErrUnavailable
				if codec == "unknown" {
					want = ErrInvalid
				}
				if !errors.Is(err, want) || writer != nil {
					t.Fatalf("unsupported codec %q returned %v", codec, err)
				}
				if entries, err := os.ReadDir(path); err != nil || len(entries) != 0 {
					t.Fatalf("unexpected side effects %v %v", entries, err)
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
			defer writer.Close()
			if _, err := writer.Commit(ctx, 1, Changes{Records: []Record{{Namespace: "docs", ID: "1", Text: "alpha"}}}); err != nil {
				t.Fatal(err)
			}
			writer.Close()
			verifyWithCLI(t, path, codec)
			writer, err = OpenWriterWithCodec(ctx, path, CodecRaw)
			if err != nil {
				t.Fatal(err)
			}
			defer writer.Close()
			if _, err := writer.Commit(ctx, 2, Changes{Records: []Record{{Namespace: "docs", ID: "2", Text: "alpha"}}}); err != nil {
				t.Fatal(err)
			}
			writer.Close()
			verifyWithCLI(t, path, CodecRaw)
			db, err := OpenDatabase(ctx, path)
			if err != nil {
				t.Fatal(err)
			}
			defer db.Close()
			got, stats, err := db.Search(ctx, Query{Text: "alpha"})
			if err != nil || got.Total != 2 || stats.Generation != 3 {
				t.Fatal(got, stats, err)
			}
		})
	}
}

func verifyWithCLI(t *testing.T, path string, want RankedCodec) {
	t.Helper()
	bin := os.Getenv("INDICIS_BIN")
	if bin == "" {
		return
	}
	if out, err := exec.Command(bin, "db", "verify", path).CombinedOutput(); err != nil {
		t.Fatalf("Rust verification failed %s %v", out, err)
	}
	out, err := exec.Command(bin, "db", "compression", path).Output()
	if err != nil {
		t.Fatal(err)
	}
	var choice struct{ Codec RankedCodec }
	if err := json.Unmarshal(out, &choice); err != nil || choice.Codec != want {
		t.Fatalf("got %s want %s %v", out, want, err)
	}
}
