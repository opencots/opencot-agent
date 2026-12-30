// SPDX-License-Identifier: MIT
package main

import (
	"testing"
	"time"

	"github.com/pion/webrtc/v4"
)

// Exercise the actual peer handler and frame pump on both local ICE paths.
// Seven bridge requests remain blocked until the test releases the server.
func testSaturatedReceipt(t *testing.T, channel *webrtc.DataChannel, frames <-chan peerFrame) {
	t.Helper()
	want := make(map[string]int)
	for i, action := range []string{"history", "history", "history", "history", "list", "list", "list", "list", "receipt"} {
		id := randomHex(16)
		if i == 7 {
			want[id] = 429
		} else if i == 8 {
			want[id] = 200
		}
		if err := channel.SendText(`{"id":"` + id + `","body":{"action":"` + action + `","session":"saturated"}}`); err != nil {
			t.Fatal(err)
		}
	}
	deadline := time.After(5 * time.Second)
	for len(want) > 0 {
		select {
		case frame := <-frames:
			if !frame.Last || want[frame.ID] != frame.Status ||
				(frame.Status == 200 && string(frame.Chunk) != `{"state":"accepted"}`) {
				t.Fatalf("unexpected overload response: %#v", frame)
			}
			delete(want, frame.ID)
		case <-deadline:
			t.Fatal("peer silently dropped a busy response or a receipt")
		}
	}
	t.Log("four histories + four lists: eighth received 429, ninth receipt received 200 while bridge saturated")
}

func TestReceiptSlotAndBoundedOverload(t *testing.T) {
	a := newPeerAdmission()
	for trial := 0; trial < 100; trial++ {
		var releases []func()
		check := func(action string, busy bool) {
			t.Helper()
			release, reason := a.reserve(action)
			if release == nil || (reason != "") != busy {
				t.Fatalf("round %d, %s: expected busy=%v, got %q", trial, action, busy, reason)
			}
			releases = append(releases, release)
		}
		for i := 0; i < 4; i++ {
			check("history", false)
		}
		for i := 0; i < 4; i++ {
			check("list", i == 3)
		}
		check("receipt", false)
		for i := 0; i < 7; i++ {
			check("receipt", true)
		}
		if release, _ := a.reserve("history"); release != nil {
			t.Fatal("overload messages must also be bounded")
		}
		for _, release := range releases {
			release()
		}
	}
}
