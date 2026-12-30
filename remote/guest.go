// SPDX-License-Identifier: MIT
package main

import (
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"net/http"
	"regexp"
	"strings"
	"time"
	"unicode"
)

// A guest authorizes against the current local policy before the browser
// receives ICE credentials. Neither the policy nor an account directory is
// mirrored on the hub. Older helpers only poll for ordinary owner offers.
const guestHeader = "X-OpenCoT-Guest-Check"
const checkTimeout = 8 * time.Second

var numericUID = regexp.MustCompile("^[0-9]{1,20}$")

// Browser grants are readable by the client. In particular the guest never
// receives the enrollment owner's ID or its profile. Only a signed check,
// sent exclusively to the enrolled helper, carries a display name or UID.
func (e enrollment) validAudience(g grant) bool {
	switch g.Kind {
	case "peer", "browser":
		return g.Owner == e.Owner && g.Subject == "" && g.ServiceID == "" && g.Name == "" && g.UID == ""
	case "guest-check", "guest-peer", "guest-browser":
		if !directoryAccountID.MatchString(g.Subject) || g.Subject == e.Owner || !requestPattern.MatchString(g.ID) {
			return false
		}
		if g.Kind == "guest-check" {
			return g.Owner == e.Owner && g.ServiceID == "" && g.Offer == ""
		}
		if !directoryAccountID.MatchString(g.ServiceID) || g.Name != "" || g.UID != "" {
			return false
		}
		if g.Kind == "guest-browser" {
			return g.Owner == "" && g.Offer == ""
		}
		return g.Owner == e.Owner && digestPattern.MatchString(g.Offer)
	default:
		return false
	}
}

type guestDecision struct {
	Allowed   bool   `json:"allowed"`
	ServiceID string `json:"serviceId,omitempty"`
}

type guestCheck struct {
	offer   offer
	claimed bool
	done    chan guestDecision
}

// Protected by hub.mu, isolated by enrollment. Only in-flight checks and
// the IDs of unspent single-use offer tickets are kept for each instance.
type guestQueue struct {
	capableUntil time.Time
	pending      map[string]*guestCheck
	tickets      map[string]int64
	window       time.Time
	count        int
	byAccount    map[string]int
}

func (q *guestQueue) observe(enabled bool) {
	if enabled {
		q.capableUntil = time.Now().Add(25 * time.Second)
	} else {
		q.capableUntil = time.Time{}
		q.tickets = nil
	}
}

func (q *guestQueue) enqueue(subject string, item *guestCheck) int {
	now := time.Now()
	if !q.capableUntil.After(now) {
		return http.StatusServiceUnavailable
	}
	if !now.Before(q.window) {
		q.window = now.Add(30 * time.Second)
		q.count = 0
		q.byAccount = make(map[string]int)
	}
	// A direct attempt and its TURN fallback count separately. Keep room
	// for rapid reconnects, without allowing one account to fill the queue.
	if len(q.pending) >= 8 || q.count >= 64 || q.byAccount[subject] >= 8 {
		return http.StatusTooManyRequests
	}
	q.count++
	q.byAccount[subject]++
	if q.pending == nil {
		q.pending = make(map[string]*guestCheck)
	}
	q.pending[item.offer.ID] = item
	return 0
}

func (q *guestQueue) claim() (offer, bool) {
	for _, p := range q.pending {
		if !p.claimed {
			p.claimed = true
			return p.offer, true
		}
	}
	return offer{}, false
}

func (q *guestQueue) issue(id string, until int64) {
	if q.tickets == nil {
		q.tickets = make(map[string]int64)
	}
	now := time.Now().Unix()
	for key, t := range q.tickets {
		if t <= now {
			delete(q.tickets, key)
		}
	}
	q.tickets[id] = until
}

func (q *guestQueue) take(id string) bool {
	until := q.tickets[id]
	delete(q.tickets, id)
	return until > time.Now().Unix() && time.Now().Before(q.capableUntil)
}

func (h *hub) guestDevice(subject, service, device string) string {
	mac := hmac.New(sha256.New, []byte(h.Secret))
	mac.Write([]byte("guest:" + subject + ":" + service + ":" + device))
	return fmt.Sprintf("%x", mac.Sum(nil)[:8])
}

func (h *hub) guestAuth(w http.ResponseWriter, r *http.Request, session webSession, device string, relayOnly *bool) {
	if !directoryAccountID.MatchString(session.AccountID) || session.AccountID == h.Owner {
		reject(w, http.StatusUnauthorized)
		return
	}
	id := randomHex(16)
	check := grant{Kind: "guest-check", Agent: h.Agent, Owner: h.Owner, Subject: session.AccountID,
		Device: h.guestDevice(session.AccountID, "", device), ID: id, Until: time.Now().Add(checkTimeout).Unix()}
	// Display only. A display name is mutable and is never an identity key.
	if name := strings.TrimSpace(session.Name); name != "" && strings.IndexFunc(name, func(r rune) bool { return !unicode.IsPrint(r) }) < 0 {
		if encoded, _ := json.Marshal(name); len(encoded) <= 256 {
			check.Name = name
		}
	}
	if numericUID.MatchString(session.UID) {
		check.UID = session.UID
	}
	pending := &guestCheck{offer: offer{ID: id, Grant: h.token(check), Check: true}, done: make(chan guestDecision, 1)}
	h.mu.Lock()
	if status := h.guests.enqueue(session.AccountID, pending); status != 0 {
		h.mu.Unlock()
		reject(w, status)
		return
	}
	close(h.notify)
	h.notify = make(chan struct{})
	h.mu.Unlock()
	defer func() {
		h.mu.Lock()
		delete(h.guests.pending, id)
		h.mu.Unlock()
	}()
	timeout := time.NewTimer(time.Until(time.Unix(check.Until, 0)))
	defer timeout.Stop()
	select {
	case <-timeout.C:
		reject(w, http.StatusServiceUnavailable)
	case <-r.Context().Done():
		return
	case decision := <-pending.done:
		now := time.Now()
		if !decision.Allowed || !directoryAccountID.MatchString(decision.ServiceID) ||
			check.Until <= now.Unix() || !session.Expiry.After(now) {
			reject(w, http.StatusForbidden)
			return
		}
		scoped := h.guestDevice(session.AccountID, decision.ServiceID, device)
		g := grant{Kind: "guest-browser", Agent: h.Agent, Subject: session.AccountID, ServiceID: decision.ServiceID,
			Device: scoped, ID: id, Until: min(now.Add(time.Minute).Unix(), session.Expiry.Unix())}
		h.mu.Lock()
		h.guests.issue(id, g.Until)
		h.mu.Unlock()
		writeJSON(w, http.StatusOK, map[string]any{"guest": true, "token": h.token(g), "device": scoped, "ice": h.ice(scoped, relayOnly)})
	}
}

func (h *hub) finishGuestCheck(w http.ResponseWriter, r *http.Request) {
	if !h.agentRequest(w, r) {
		return
	}
	var decision guestDecision
	if readJSON(r.Body, 256, &decision) != nil || decision.Allowed && !directoryAccountID.MatchString(decision.ServiceID) {
		reject(w, http.StatusBadRequest)
		return
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	id := r.PathValue("id")
	p := h.guests.pending[id]
	if p == nil || !p.claimed {
		reject(w, http.StatusNotFound)
		return
	}
	delete(h.guests.pending, id)
	p.done <- decision
	w.WriteHeader(http.StatusNoContent)
}

// A guest-check is not SDP. The helper forwards the signed identity to the
// local runtime without interpreting any role or accepting browser input.
func (c agentConfig) checkGuest(ctx context.Context, next offer) {
	g, err := c.verify(next.Grant, "guest-check")
	if err != nil || g.ID != next.ID || g.Until > time.Now().Add(checkTimeout).Unix() {
		return
	}
	deadline, cancel := context.WithDeadline(ctx, time.Unix(g.Until, 0))
	defer cancel()
	status, body := c.bridgeRequest(deadline, next.Grant, []byte(`{"action":"authorize"}`))
	var result guestDecision
	if status != http.StatusOK || readJSON(bytes.NewReader(body), 256, &result) != nil ||
		!result.Allowed || !directoryAccountID.MatchString(result.ServiceID) {
		result = guestDecision{}
	}
	_, _ = c.signal(deadline, http.MethodPost, "/guest-check/"+g.ID, result, nil)
}
