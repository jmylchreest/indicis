package native

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"testing"
)

func TestFrameContract(t *testing.T) {
	data, err := os.ReadFile("testdata/resident-frames.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases []struct {
		Name  string
		Frame []byte
	}
	if err = json.Unmarshal(data, &cases); err != nil {
		t.Fatal(err)
	}
	for _, tc := range cases {
		t.Run(tc.Name, func(t *testing.T) {
			req := struct {
				operation
				Count  int  `json:"count"`
				Binary bool `json:"binary"`
			}{operation{"ranked", "load", 0}, 1, true}
			if tc.Name == "repeat" {
				req.Count = 2
			}
			published := false
			h := &host{Get: func(name string) ([]byte, error) {
				if name == "publish" {
					published = true
					return []byte("commit"), nil
				}
				return tc.Frame, nil
			}}
			var out struct{ ID uint64 }
			err := call(req, h, &out)
			if out.ID != 0 {
				defer (&Resident{id: out.ID}).Close()
			}
			if tc.Name == "valid" {
				if err != nil || !published || out.ID == 0 {
					t.Fatal(err)
				}
			} else if !errors.Is(err, ErrInvalid) || published || out.ID != 0 {
				t.Fatal(err, published, out)
			}
		})
	}
}

func TestLoadCancellation(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	r, _, err := OpenChunked(ctx, nil, 1, func(int) LoadRow {
		cancel()
		return LoadRow{Namespace: "n", ID: "x", Text: "never publish"}
	}, false)
	if r != nil || !errors.Is(err, context.Canceled) {
		t.Fatal(r, err)
	}
}
