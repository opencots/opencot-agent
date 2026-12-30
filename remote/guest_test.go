// SPDX-License-Identifier: MIT
package main

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/pion/webrtc/v4"
)

const guestID = "6d391ba4-235b-47d1-9218-d3e2df7cc624"
const otherID = "01976654-bc3e-4814-a3cf-9245f6d1804d"
const serviceID = "42b044ed-671c-4c72-adfa-3627fdf9c464"
const otherService = "3a097901-0156-4a9e-bc7a-dbbdc4c33f27"

func guestHub(t *testing.T) (*hub, http.Handler) {
	t.Helper()
	sessions := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		c, err := r.Cookie("__Host-oct")
		if err != nil {
			reject(w, 401)
			return
		}
		session := webSession{Current: true, Expiry: time.Now().Add(time.Hour), Name: "TaoSha", UID: "100012345679", AccountID: guestID}
		switch c.Value {
		case "owner":
			session.AccountID = testEnrollment.Owner
		case "guest":
		case "sameName":
			session.AccountID = otherID
			session.UID = "100012345680"
		case "expired":
			session.Expiry = time.Now().Add(-time.Minute)
		case "ambiguous":
			writeJSON(w, 200, []webSession{session, session})
			return
		default:
			reject(w, 401)
			return
		}
		writeJSON(w, 200, []webSession{{AccountID: "ignored"}, session})
	}))
	t.Cleanup(sessions.Close)
	h := &hub{hubConfig: hubConfig{enrollment: testEnrollment, DevOrigin: "https://portal.test", Domain: "agent.portal.test", SessionsURL: sessions.URL,
		TURN: []string{"turn:relay.test:3478"}, TURNSecret: "test-only"},
		devHost: "portal.test", notify: make(chan struct{}), peers: make(map[string]*exchange)}
	return h, h.routes()
}

type authResult struct {
	Token, Device string
	ICE           []iceServer
	Guest         bool
}

func guestPost(t *testing.T, h *hub, handler http.Handler, account, endpoint, token string, body any, code int) []byte {
	t.Helper()
	data, err := json.Marshal(body)
	if err != nil {
		t.Fatal(err)
	}
	target := "https://" + h.Domain
	if endpoint == "auth" {
		target = h.DevOrigin
	}
	req := httptest.NewRequest("POST", target+"/remote/client/"+h.Agent+"/"+endpoint, bytes.NewReader(data))
	req.Header.Set("Origin", "https://"+h.Domain)
	if account != "" {
		req.AddCookie(&http.Cookie{Name: "__Host-oct", Value: account})
	}
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	res := httptest.NewRecorder()
	handler.ServeHTTP(res, req)
	if res.Code != code {
		t.Fatalf("%s for %s returned %d, want %d", endpoint, account, res.Code, code)
	}
	if code >= 400 && strings.Contains(res.Body.String(), `"ice"`) {
		t.Fatal("unexpected ICE on denial")
	}
	return res.Body.Bytes()
}

func TestGuestRequiresVerifiedCurrentAccountAndOnlineHelper(t *testing.T) {
	h, routes := guestHub(t)
	body := map[string]any{"device": randomHex(16), "relayOnly": true}
	for _, user := range []string{"", "ambiguous", "expired"} {
		guestPost(t, h, routes, user, "auth", "", body, 401)
	}
	guestPost(t, h, routes, "guest", "auth", "", body, 503)
	h.guests.observe(true)
	h.guests.observe(false)
	guestPost(t, h, routes, "guest", "auth", "", body, 503)
	body["subject"] = testEnrollment.Owner
	guestPost(t, h, routes, "guest", "auth", "", body, 400)
	if len(h.guests.pending) != 0 || len(h.guests.tickets) != 0 || len(h.peers) != 0 {
		t.Fatal("denial created state")
	}
}

func TestGuestAdmissionLimitsAndGrantPurpose(t *testing.T) {
	var q guestQueue
	q.observe(true)
	for i := 0; i < 8; i++ {
		item := &guestCheck{offer: offer{ID: randomHex(16)}}
		if status := q.enqueue(guestID, item); status != 0 {
			t.Fatal("authorized burst refused")
		}
	}
	if q.enqueue(otherID, &guestCheck{}) != 429 {
		t.Fatal("unbounded concurrent checks")
	}
	q.pending = nil
	if q.enqueue(guestID, &guestCheck{}) != 429 || q.enqueue(otherID, &guestCheck{}) != 0 {
		t.Fatal("account rate limits not isolated")
	}
	g := grant{Agent: testEnrollment.Agent, Device: randomHex(8), ID: randomHex(16), Owner: testEnrollment.Owner, Subject: guestID, ServiceID: serviceID, Until: time.Now().Add(time.Minute).Unix(), Kind: "guest-peer", Offer: offerDigest("v=0")}
	token := testEnrollment.token(g)
	if _, err := testEnrollment.verify(token, "guest-peer"); err != nil {
		t.Fatal(err)
	}
	for _, kind := range []string{"guest-browser", "browser", "peer", "guest-check"} {
		if _, err := testEnrollment.verify(token, kind); err == nil {
			t.Fatalf("guest peer accepted as %s", kind)
		}
	}
	for _, invalid := range []func(*grant){
		func(g *grant) { g.Subject = g.Owner },
		func(g *grant) { g.Subject = "" },
		func(g *grant) { g.ServiceID = "" },
		func(g *grant) { g.Kind = "peer" },
		func(g *grant) { g.Kind = "guest-browser" },
		func(g *grant) { g.Kind = "guest-check" },
	} {
		bad := g
		invalid(&bad)
		if _, err := testEnrollment.verify(testEnrollment.token(bad), bad.Kind); err == nil {
			t.Fatal("accepted mixed identity")
		}
	}
}

// Exercise the real helper, signed preflight, WebRTC connection, and the
// post-revocation status code without contacting a live account or TURN.
func TestGuestVerifiedAcrossSignalingAndDataChannel(t *testing.T) {
	h, routes := guestHub(t)
	var revoked atomic.Bool
	var second atomic.Bool
	bridgeToken := randomHex(32)
	bridge := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/call" || r.Header.Get("Authorization") != "Bearer "+bridgeToken {
			t.Error("bad bridge request")
			reject(w, 403)
			return
		}
		body, _ := io.ReadAll(r.Body)
		signed := r.Header.Get("X-OpenCoT-Peer")
		if string(body) == `{"action":"authorize"}` {
			g, err := h.verify(signed, "guest-check")
			if err != nil || g.Name != "TaoSha" || g.Owner != h.Owner {
				t.Error("missing verified guest identity")
				reject(w, 403)
				return
			}
			if g.Subject == otherID && g.UID == "100012345680" {
				reject(w, 403)
				return
			}
			if g.Subject != guestID || g.UID != "100012345679" {
				t.Error("account substituted")
				reject(w, 403)
				return
			}
			if revoked.Load() {
				reject(w, 403)
				return
			}
			service := serviceID
			if second.Load() {
				service = otherService
			}
			writeJSON(w, 200, guestDecision{Allowed: true, ServiceID: service})
			return
		}
		g, err := h.verify(signed, "guest-peer")
		if err != nil || g.Subject != guestID || g.ServiceID != serviceID || g.Owner != h.Owner {
			t.Error("missing guest scope")
			reject(w, 403)
			return
		}
		if revoked.Load() || second.Load() {
			reject(w, 403)
			return
		}
		writeJSON(w, 200, map[string]bool{"guest": true})
	}))
	defer bridge.Close()
	signal := httptest.NewTLSServer(routes)
	defer signal.Close()
	h.devHost = strings.TrimPrefix(signal.URL, "https://")
	h.DevOrigin = signal.URL
	saved := httpClient
	httpClient = signal.Client()
	defer func() { httpClient = saved }()
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() {
		done <- runAgent(ctx, agentConfig{enrollment: h.enrollment, Signal: signal.URL, Bridge: bridge.URL + "/call", BridgeToken: bridgeToken}, nil)
	}()
	defer func() {
		cancel()
		if err := <-done; err != nil {
			t.Error(err)
		}
	}()
	for deadline := time.Now().Add(4 * time.Second); ; {
		h.mu.Lock()
		ready := !h.guests.capableUntil.IsZero()
		h.mu.Unlock()
		if ready {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("helper not polling")
		}
		time.Sleep(10 * time.Millisecond)
	}
	device := randomHex(16)
	auth := func(user string, relayOnly bool, want int) authResult {
		t.Helper()
		data := guestPost(t, h, routes, user, "auth", "", map[string]any{"device": device, "relayOnly": relayOnly}, want)
		var res authResult
		if json.Unmarshal(data, &res) != nil {
			t.Fatal("malformed result")
		}
		if want != 200 && (res.Token != "" || len(res.ICE) != 0) {
			t.Fatal("unauthorized browser credentials")
		}
		return res
	}
	auth("sameName", true, 403)
	owner := auth("owner", false, 200)
	guest := auth("guest", false, 200)
	relay := auth("guest", true, 200)
	if !guest.Guest || owner.Guest || owner.Device == guest.Device || guest.Device != relay.Device || len(relay.ICE) != 1 || relay.ICE[0].Credential == "" || guest.ICE[0].Credential != "" {
		t.Fatal("incorrect guest scope or ICE")
	}
	raw, _, _ := strings.Cut(guest.Token, ".")
	decoded, err := base64.RawURLEncoding.DecodeString(raw)
	if err != nil || bytes.Contains(decoded, []byte(h.Owner)) || bytes.Contains(decoded, []byte(h.Secret)) || bytes.Contains(decoded, []byte("TaoSha")) {
		t.Fatal("private fields in browser token")
	}
	g, err := h.verify(guest.Token, "guest-browser")
	if err != nil || g.ServiceID != serviceID || g.Subject != guestID || g.Owner != "" {
		t.Fatal("bad guest browser grant")
	}
	approveURL := h.DevOrigin + "/remote/agent/" + h.Agent + "/guest-check/" + g.ID
	for _, tc := range []struct {
		auth string
		want int
	}{{guest.Token, 403}, {h.Secret, 404}} {
		req := httptest.NewRequest("POST", approveURL, strings.NewReader(`{"allowed":false}`))
		req.Header.Set("Authorization", "Bearer "+tc.auth)
		res := httptest.NewRecorder()
		routes.ServeHTTP(res, req)
		if res.Code != tc.want {
			t.Fatal("approval replayed")
		}
	}
	pc, err := webrtc.NewPeerConnection(webrtc.Configuration{})
	if err != nil {
		t.Fatal(err)
	}
	defer pc.Close()
	ch, err := pc.CreateDataChannel("opencot", nil)
	if err != nil {
		t.Fatal(err)
	}
	opened := make(chan struct{})
	responses := make(chan peerFrame, 4)
	ch.OnOpen(func() { close(opened) })
	ch.OnMessage(func(message webrtc.DataChannelMessage) {
		var frame peerFrame
		if json.Unmarshal(message.Data, &frame) == nil {
			responses <- frame
		}
	})
	local, err := pc.CreateOffer(nil)
	if err != nil {
		t.Fatal(err)
	}
	complete := webrtc.GatheringCompletePromise(pc)
	if err = pc.SetLocalDescription(local); err != nil {
		t.Fatal(err)
	}
	select {
	case <-complete:
	case <-time.After(8 * time.Second):
		t.Fatal("ICE timeout")
	}
	offerBody := map[string]string{"sdp": pc.LocalDescription().SDP}
	response := guestPost(t, h, routes, "", "offer", guest.Token, offerBody, 202)
	guestPost(t, h, routes, "", "offer", guest.Token, offerBody, 403)
	var exchange struct{ ID string }
	if json.Unmarshal(response, &exchange) != nil || exchange.ID == "" {
		t.Fatal("missing offer")
	}
	answer := func(token string) *httptest.ResponseRecorder {
		req := httptest.NewRequest("GET", "https://"+h.Domain+"/remote/client/"+h.Agent+"/answer/"+exchange.ID, nil)
		req.Header.Set("Authorization", "Bearer "+token)
		res := httptest.NewRecorder()
		routes.ServeHTTP(res, req)
		return res
	}
	if answer(owner.Token).Code != 404 {
		t.Fatal("owner token could read guest answer")
	}
	for deadline := time.Now().Add(10 * time.Second); ; {
		res := answer(guest.Token)
		if res.Code == 200 {
			var a struct{ SDP string }
			if json.Unmarshal(res.Body.Bytes(), &a) != nil || pc.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeAnswer, SDP: a.SDP}) != nil {
				t.Fatal("invalid answer")
			}
			break
		}
		if res.Code != 204 || time.Now().After(deadline) {
			t.Fatalf("timed out waiting for guest answer: %d", res.Code)
		}
		time.Sleep(25 * time.Millisecond)
	}
	select {
	case <-opened:
	case <-time.After(10 * time.Second):
		t.Fatal("no channel")
	}
	rpc := func(want int) {
		t.Helper()
		id := randomHex(16)
		if err := ch.SendText(`{"id":"` + id + `","body":{"action":"list"}}`); err != nil {
			t.Fatal(err)
		}
		select {
		case result := <-responses:
			if result.ID != id || result.Status != want || !result.Last {
				t.Fatalf("guest status %d, want %d", result.Status, want)
			}
		case <-time.After(5 * time.Second):
			t.Fatal("bridge timeout")
		}
	}
	rpc(200)
	revoked.Store(true)
	rpc(403)
	auth("guest", true, 403)
	second.Store(true)
	revoked.Store(false)
	refreshed := auth("guest", false, 200)
	if refreshed.Device == guest.Device {
		t.Fatal("renewal reused revoked device scope")
	}
	rpc(403)
}
