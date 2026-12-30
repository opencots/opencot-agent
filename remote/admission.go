// SPDX-License-Identifier: MIT
package main

// Keep an eighth bridge slot available for a receipt. Tiny busy responses
// never enter the bridge and have a separate, bounded queue. Hold each
// reservation until its last frame leaves the pump or the pump is aborted.
type peerAdmission struct {
	total, ordinary, histories, busy chan struct{}
}

func newPeerAdmission() *peerAdmission {
	return &peerAdmission{
		total: make(chan struct{}, 8), ordinary: make(chan struct{}, 7),
		histories: make(chan struct{}, 4), busy: make(chan struct{}, 8),
	}
}

func (a *peerAdmission) reserve(action string) (release func(), reason string) {
	limits := []chan struct{}{a.total}
	if action != "receipt" {
		limits = append(limits, a.ordinary)
	}
	if action == "history" {
		limits = append(limits, a.histories)
	}
	for i, slot := range limits {
		select {
		case slot <- struct{}{}:
		default:
			for _, prior := range limits[:i] {
				<-prior
			}
			select {
			case a.busy <- struct{}{}:
				message := `{"error":"Peer busy"}`
				if slot == a.histories {
					message = `{"error":"History busy"}`
				}
				return func() { <-a.busy }, message
			default:
				return nil, ""
			}
		}
	}
	return func() {
		for _, slot := range limits {
			<-slot
		}
	}, ""
}
