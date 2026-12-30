// SPDX-License-Identifier: MIT
package main

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"sort"
	"sync/atomic"
	"testing"
	"time"

	"github.com/pion/webrtc/v4"
)

type stoppedWire struct{}

func (stoppedWire) ReadyState() webrtc.DataChannelState { return webrtc.DataChannelStateClosed }
func (stoppedWire) BufferedAmount() uint64              { return sendWindow + 1 }
func (stoppedWire) SendText(string) error               { return errors.New("closed") }
func TestStalledChannelReleasesEveryRequest(t *testing.T) {
	p := &framePump{ch: stoppedWire{}}
	done := make(chan bool, 9)
	for i := 0; i < 8; i++ {
		p.submit("ignored", 200, make([]byte, frameSize+1), func() { done <- true })
	}
	for i := 0; i < 8; i++ {
		select {
		case <-done:
		case <-time.After(time.Second):
			t.Fatal("admission not released")
		}
	}
}
func TestNoStarvationOrLoss(t *testing.T) {
	p := &framePump{running: true}
	seen := map[string][]byte{}
	finished := map[string]bool{}
	released := 0
	payload := bytes.Repeat([]byte("text/delete/control/done"), 3000)
	for _, id := range []string{"a", "b"} {
		p.submit(id, 200, payload, func() { released++ })
	}
	for i := 0; i < 48; i++ {
		p.submit(fmt.Sprint(i), 403, []byte("revoked"), func() { released++ })
	}
	streak := 0
	for {
		f, done, ok := p.next()
		if !ok {
			break
		}
		if finished[f.ID] {
			t.Fatal("extra frame after last")
		}
		if f.Status == 403 {
			streak++
			if streak > 3 && (!finished["a"] || !finished["b"]) {
				t.Fatal("starved history")
			}
		} else {
			streak = 0
			seen[f.ID] = append(seen[f.ID], f.Chunk...)
		}
		if f.Last {
			finished[f.ID] = true
			done()
		}
	}
	if released != 50 || len(finished) != 50 || !bytes.Equal(seen["a"], payload) || !bytes.Equal(seen["b"], payload) {
		t.Fatal("missing response")
	}
}

// Deterministic single bottleneck, not a measurement of an actual TURN server.
// Include JSON/base64 wire bytes. Assume identical available bandwidth for
// both paths. Compare against a serial writer allowed to finish (no cutoff).
func TestShortFrameOvertakesHistory(t *testing.T) {
	const perSecond = 125000
	const rtt = .4
	p := &framePump{running: true}
	history := bytes.Repeat([]byte{'x'}, 2<<20)
	p.submit("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", 200, history, func() {})
	var received []byte
	var receipts []float64
	var peak int
	var historyEnd, clock, tail float64
	n := 0
	sent := map[string]float64{}
	for {
		if (tail-clock)*perSecond > sendWindow {
			clock = tail - float64(sendWindow)/perSecond
		}
		if n < 20 && clock >= float64(n)+0.5 {
			id := fmt.Sprintf("%032d", n)
			p.submit(id, 200, []byte(`{"state":"accepted"}`), func() {})
			sent[id] = clock
			n++
		}
		f, done, ok := p.next()
		if !ok {
			break
		}
		raw, _ := json.Marshal(f)
		tail += float64(len(raw)) / perSecond
		peak = max(peak, int((tail-clock)*perSecond))
		if f.ID[0] == 'a' {
			received = append(received, f.Chunk...)
			if f.Last {
				historyEnd = tail + rtt/2
			}
		} else {
			if historyEnd != 0 {
				t.Fatal("receipt arrived after history")
			}
			receipts = append(receipts, tail-sent[f.ID]+rtt)
		}
		if done != nil {
			done()
		}
	}
	if !bytes.Equal(received, history) || len(receipts) != 20 || peak > sendWindow+17000 {
		t.Fatal("lost response or exceeded window")
	}
	sort.Float64s(receipts)
	var baseline []float64
	for _, arrival := range sent {
		baseline = append(baseline, historyEnd-arrival+rtt/2)
	}
	sort.Float64s(baseline)
	if receipts[18] > .85 || receipts[18] >= baseline[18] {
		t.Fatal("unexpected latency")
	}
	t.Logf("serial model p95 %.3fs, priority p95 %.3fs, peak %d bytes, history 100%% in %.3fs", baseline[18], receipts[18], peak, historyEnd)
}

// Optional local integration run: pace an actual Pion data channel at
// 1 Mbps and add 200ms each way for the request and response. Use the
// existing fixture's real host candidate and isolated loopback TURN server.
type pacedWire struct {
	*webrtc.DataChannel
	peak atomic.Uint64
}

func (w *pacedWire) SendText(s string) error {
	time.Sleep(time.Second * time.Duration(len(s)) / 125000)
	w.peak.Store(max(w.peak.Load(), w.BufferedAmount()+uint64(len(s))))
	return w.DataChannel.SendText(s)
}
func measureSlowChannel(t *testing.T, ch *webrtc.DataChannel, frames <-chan peerFrame, serial bool) time.Duration {
	wire := &pacedWire{DataChannel: ch}
	p := &framePump{ch: wire}
	data := bytes.Repeat([]byte{'x'}, 2<<20)
	history := randomHex(16)
	start := time.Now()
	finished := make(chan struct{})
	p.submit(history, 200, data, func() { close(finished) })
	sent := map[string]time.Time{}
	var samples []time.Duration
	var got []byte
	var completed time.Duration
	send := time.NewTicker(time.Second)
	defer send.Stop()
	timeout := time.After(55 * time.Second)
	for {
		select {
		case <-timeout:
			t.Fatal("paced response did not finish")
		case <-send.C:
			if len(sent) >= 20 {
				continue
			}
			id := randomHex(16)
			sent[id] = time.Now()
			time.AfterFunc(200*time.Millisecond, func() {
				if serial {
					<-finished
				}
				p.submit(id, 200, []byte(`{"state":"accepted"}`), func() {})
			})
		case f := <-frames:
			if f.ID != history {
				if !f.Last || sent[f.ID].IsZero() {
					t.Fatal("unexpected receipt")
				}
				samples = append(samples, time.Since(sent[f.ID])+200*time.Millisecond)
			} else {
				got = append(got, f.Chunk...)
				if f.Last {
					<-finished
					if (!serial && len(samples) != 20) || !bytes.Equal(got, data) {
						t.Fatal("short frames delayed or history incomplete")
					}
					completed = time.Since(start)
				}
			}
			if completed != 0 && len(samples) == 20 {
				sort.Slice(samples, func(i, j int) bool { return samples[i] < samples[j] })
				t.Logf("paced serial=%t p95=%s, peak=%d bytes, 2 MiB history complete in %s", serial, samples[18], wire.peak.Load(), completed)
				if !serial && samples[18] > 2*time.Second {
					t.Fatal("short receipt delayed")
				}
				return samples[18]
			}
		}
	}
}
