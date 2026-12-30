// SPDX-License-Identifier: MIT
package main

import (
	"encoding/json"
	"sync"
	"time"

	"github.com/pion/webrtc/v4"
)

const frameSize = 12 << 10
const sendWindow = 48 << 10

type frameOutput interface {
	ReadyState() webrtc.DataChannelState
	BufferedAmount() uint64
	SendText(string) error
}
type response struct {
	id      string
	status  int
	data    []byte
	release func()
}

// A request keeps its admission slot until the final frame is handed off.
// At most 8 full responses (4 histories), plus 8 tiny busy responses.
type framePump struct {
	mu          sync.Mutex
	ch          frameOutput
	running     bool
	short, long []*response
	burst       int
}

func (p *framePump) submit(id string, status int, data []byte, release func()) {
	p.mu.Lock()
	defer p.mu.Unlock()
	r := &response{id, status, data, release}
	if len(data) <= frameSize {
		p.short = append(p.short, r)
	} else {
		p.long = append(p.long, r)
	}
	if !p.running {
		p.running = true
		go p.run()
	}
}

// Only interleave between IDs. Existing readers assemble ordered chunks
// per request. No coalescing of removals, actions, approvals or completions.
func (p *framePump) next() (peerFrame, func(), bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	var r *response
	if len(p.short) > 0 && (len(p.long) == 0 || p.burst < 3) {
		r, p.short[0] = p.short[0], nil
		p.short = p.short[1:]
		p.burst++
	} else if len(p.long) > 0 {
		r, p.long[0] = p.long[0], nil
		p.long = p.long[1:]
		p.burst = 0
	} else {
		p.short, p.long = nil, nil
		p.burst = 0
		p.running = false
		return peerFrame{}, nil, false
	}
	n := min(len(r.data), frameSize)
	frame := peerFrame{ID: r.id, Status: r.status, Chunk: r.data[:n], Last: n == len(r.data)}
	if frame.Last {
		return frame, r.release, true
	}
	r.data = r.data[n:]
	p.long = append(p.long, r)
	return frame, nil, true
}
func (p *framePump) abort() {
	p.mu.Lock()
	defer p.mu.Unlock()
	for _, r := range append(p.long, p.short...) {
		r.release()
	}
	p.long, p.short, p.running = nil, nil, false
}
func (p *framePump) run() {
	for {
		// Bound stalls, not total transfer time. At 1 Mbps 2 MiB of framed
		// history needs over 20s. Select the next ID *after* backpressure.
		deadline := time.Now().Add(10 * time.Second)
		for p.ch.BufferedAmount() > sendWindow {
			if p.ch.ReadyState() != webrtc.DataChannelStateOpen || time.Now().After(deadline) {
				p.abort()
				return
			}
			time.Sleep(10 * time.Millisecond)
		}
		frame, release, ok := p.next()
		if !ok {
			return
		}
		data, err := json.Marshal(frame)
		if err == nil {
			err = p.ch.SendText(string(data))
		}
		if release != nil {
			release()
		}
		if err != nil {
			p.abort()
			return
		}
	}
}
