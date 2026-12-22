package indicis

import (
	"context"
	"reflect"
	"testing"
	"time"
)

// The first Err checks entry, the second starts native work, and the third
// observes a running scan/build (or the final poll for an empty build).
type checkpointContext struct {
	context.Context
	polls  int
	atPoll func()
}

func (c *checkpointContext) Err() error {
	c.polls++
	if c.polls == 3 {
		c.atPoll()
	}
	return c.Context.Err()
}

// Simulate cancellation just after a successful native context check.
type afterPoll struct {
	context.Context
	remaining int
	cancel    func()
}

func (c *afterPoll) Err() error {
	err := c.Context.Err()
	c.remaining--
	if c.remaining == 0 {
		c.cancel()
	}
	return err
}

func TestResidentCancellation(t *testing.T) {
	bg := context.Background()
	r, _, err := symbolClient(false).OpenChunked(bg, symbolRows(500), BinaryV1)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	q := Query{Text: "HTTPClient"}
	opts := ResidentOptions{Engines: []Engine{Trigram}, Budget: 8 << 20}
	expired, stop := context.WithDeadline(bg, time.Now().Add(-time.Second))
	defer stop()
	if err = r.Configure(expired, opts); err != context.DeadlineExceeded {
		t.Fatal(err)
	}
	if _, _, err = r.SearchWith(expired, q, Selection{}, true); err != context.DeadlineExceeded {
		t.Fatal(err)
	}
	for _, config := range []ResidentOptions{opts, {}} {
		ctx, cancel := context.WithCancel(bg)
		err = r.Configure(&checkpointContext{ctx, 0, cancel}, config)
		cancel()
		if err != context.Canceled {
			t.Fatalf("configure returned %v", err)
		}
	}
	if _, err = r.Explain(bg, q, Selection{Engines: opts.Engines}); err != ErrUnavailable {
		t.Fatal(err)
	}
	if err = r.Configure(bg, opts); err != nil {
		t.Fatal(err)
	}
	late, stopLate := context.WithCancel(bg)
	defer stopLate()
	if err = r.Configure(&afterPoll{late, 3, stopLate}, ResidentOptions{}); err != nil || late.Err() != context.Canceled {
		t.Fatalf("publication race %v, %v", err, late.Err())
	}
	if _, err = r.Explain(bg, q, Selection{Engines: opts.Engines}); err != ErrUnavailable {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(bg)
	defer cancel()
	reached, release := make(chan struct{}), make(chan struct{})
	done := make(chan struct{})
	go func() {
		defer close(done)
		got, d, err := r.SearchWith(&checkpointContext{ctx, 0, func() { close(reached); <-release }}, q, Selection{}, true)
		if err != context.Canceled || d != nil || !reflect.DeepEqual(got, Result{}) {
			t.Errorf("partial search or wrong error %v", err)
		}
	}()
	select {
	case <-reached:
	case <-done:
		t.Fatal("missed scan checkpoint")
	}
	got, _, err := r.SearchWith(bg, q, Selection{}, false)
	closed := make(chan struct{})
	go func() { r.Close(); close(closed) }()
	cancel()
	close(release)
	<-done
	<-closed
	if err != nil || got.Total != 500 {
		t.Fatal(got.Total, err)
	}
}

func BenchmarkResidentCancellation(b *testing.B) {
	for _, n := range []int{1, 5000} {
		name := "short"
		if n > 1 {
			name = "broad"
		}
		bg := context.Background()
		r, _, err := symbolClient(false).OpenChunked(bg, symbolRows(n), BinaryV1)
		if err != nil {
			b.Fatal(err)
		}
		defer r.Close()
		q := Query{Text: "HTTPClient"}
		ctx, cancel := context.WithCancel(bg)
		defer cancel()
		for _, mode := range []string{"background", "enabled", "cancel"} {
			b.Run(name+"/"+mode, func(b *testing.B) {
				var latency time.Duration
				for i := 0; i < b.N; i++ {
					call := bg
					var start time.Time
					if mode == "enabled" {
						call = ctx
					}
					if mode == "cancel" {
						child, stop := context.WithCancel(bg)
						call = &afterPoll{child, 2, func() { start = time.Now(); stop() }}
					}
					_, _, err := r.SearchWith(call, q, Selection{}, false)
					if mode == "cancel" {
						if err != context.Canceled || start.IsZero() {
							b.Fatal(err)
						}
						latency += time.Since(start)
					} else if err != nil {
						b.Fatal(err)
					}
				}
				if mode == "cancel" {
					b.ReportMetric(float64(latency.Nanoseconds())/float64(b.N), "ns/cancel")
				}
			})
		}
	}
}
