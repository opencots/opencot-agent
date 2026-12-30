// SPDX-License-Identifier: MIT
package main

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/pion/logging"
	"github.com/pion/turn/v5"
	"github.com/pion/webrtc/v4"
)

var testEnrollment = enrollment{Agent: strings.Repeat("a", 26), Owner: "test-owner", Secret: strings.Repeat("1", 64)}

func TestOnlyThePortalOwnerCanRequestAGrant(t *testing.T) {
	sessions := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		cookie, err := r.Cookie("__Host-oct")
		if err != nil {
			w.WriteHeader(401)
			return
		}
		writeJSON(w, 200, []webSession{{AccountID: cookie.Value, Current: true, Expiry: time.Now().Add(time.Minute)}})
	}))
	defer sessions.Close()
	h := &hub{hubConfig: hubConfig{enrollment: testEnrollment, DevOrigin: "https://portal.test", Domain: "agent.portal.test", SessionsURL: sessions.URL}, devHost: "portal.test"}
	handler := h.routes()
	for _, check := range []struct {
		owner, origin string
		status        int
	}{{"", h.DevOrigin, 401}, {"another", h.DevOrigin, 401}, {h.Owner, "https://other.test", 403}, {h.Owner, "https://" + h.Agent + "." + h.Domain, 403}, {h.Owner, "https://" + h.Domain, 200}} {
		r := httptest.NewRequest("POST", h.DevOrigin+"/remote/client/"+h.Agent+"/auth", strings.NewReader(`{"device":"`+strings.Repeat("a", 32)+`"}`))
		r.Header.Set("Origin", check.origin)
		if check.owner != "" {
			r.AddCookie(&http.Cookie{Name: "__Host-oct", Value: check.owner})
		}
		w := httptest.NewRecorder()
		handler.ServeHTTP(w, r)
		if w.Code != check.status {
			t.Fatalf("status %d, wanted %d", w.Code, check.status)
		}
		if w.Code == 200 {
			var response struct{ Token, Device string }
			if json.Unmarshal(w.Body.Bytes(), &response) != nil {
				t.Fatal("invalid authorization response")
			}
			g, err := h.verify(response.Token, "browser")
			if err != nil || g.Owner != h.Owner || g.Device != response.Device {
				t.Fatal("browser grant did not bind the owner and device")
			}
			if _, err := h.verify(response.Token, "peer"); err == nil {
				t.Fatal("browser grant accepted as agent grant")
			}
		}
	}
}

func TestBrowserAndAgentReceiveOnlyTheRequestedICETransport(t *testing.T) {
	sessions := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, 200, []webSession{{AccountID: testEnrollment.Owner, Current: true, Expiry: time.Now().Add(time.Minute)}})
	}))
	defer sessions.Close()
	h := &hub{
		hubConfig: hubConfig{enrollment: testEnrollment, DevOrigin: "https://portal.test", Domain: "agent.portal.test", SessionsURL: sessions.URL,
			STUN: []string{"stun:relay.test:3478"}, TURN: []string{"turn:relay.test:3478?transport=udp"}, TURNSecret: "fixture-turn"},
		devHost: "portal.test", notify: make(chan struct{}), peers: make(map[string]*exchange),
	}
	handler := h.routes()
	device, portal := strings.Repeat("a", 32), h.DevOrigin+"/remote/client/"+h.Agent
	for _, relayOnly := range []bool{false, true} {
		t.Run(map[bool]string{false: "direct", true: "relay"}[relayOnly], func(t *testing.T) {
			checkICE := func(ice []iceServer) {
				t.Helper()
				if len(ice) != 1 || len(ice[0].URLs) != 1 {
					t.Fatalf("expected one scoped ICE server, got %d", len(ice))
				}
				if !relayOnly && (ice[0].URLs[0] != h.STUN[0] || ice[0].Username != "" || ice[0].Credential != "") {
					t.Fatal("direct attempt received relay configuration")
				}
				if relayOnly && (ice[0].URLs[0] != h.TURN[0] || ice[0].Username == "" || ice[0].Credential == "") {
					t.Fatal("relay attempt did not receive authorized TURN configuration")
				}
			}
			post := func(path, token string, body any) *httptest.ResponseRecorder {
				t.Helper()
				raw, err := json.Marshal(body)
				if err != nil {
					t.Fatal(err)
				}
				origin := "https://" + h.Domain
				target := origin + "/remote/client/" + h.Agent + path
				if path == "/auth" {
					target = portal + path
				}
				r := httptest.NewRequest(http.MethodPost, target, bytes.NewReader(raw))
				r.Header.Set("Origin", origin)
				if path == "/auth" {
					r.AddCookie(&http.Cookie{Name: "__Host-oct", Value: "fixture-session"})
				} else {
					r.Header.Set("Authorization", "Bearer "+token)
				}
				w := httptest.NewRecorder()
				handler.ServeHTTP(w, r)
				return w
			}
			accessResponse := post("/auth", "", map[string]any{"device": device, "relayOnly": relayOnly})
			var access struct {
				Token string
				ICE   []iceServer
			}
			if accessResponse.Code != 200 || json.Unmarshal(accessResponse.Body.Bytes(), &access) != nil {
				t.Fatalf("could not sign in for route: %d", accessResponse.Code)
			}
			checkICE(access.ICE)
			offerResponse := post("/offer", access.Token, map[string]any{"sdp": "v=0\r\n", "relayOnly": relayOnly})
			if offerResponse.Code != 202 {
				t.Fatalf("offer rejected: %d", offerResponse.Code)
			}
			r := httptest.NewRequest(http.MethodGet, h.DevOrigin+"/remote/agent/"+h.Agent+"/offer", nil)
			r.Header.Set("Authorization", "Bearer "+h.Secret)
			w := httptest.NewRecorder()
			handler.ServeHTTP(w, r)
			var next offer
			if w.Code != 200 || json.Unmarshal(w.Body.Bytes(), &next) != nil || next.RelayOnly != relayOnly {
				t.Fatalf("agent received wrong offer: %d", w.Code)
			}
			checkICE(next.ICE)
		})
	}
}

func TestPublicTURNAllocation(t *testing.T) {
	file := os.Getenv("OPENCOT_REMOTE_TEST_HUB_CONFIG")
	if file == "" {
		t.Skip("public TURN configuration was not supplied")
	}
	config, err := os.Open(file)
	if err != nil {
		t.Fatal(err)
	}
	defer config.Close()
	var c hubConfig
	if err := readJSON(config, 32<<10, &c); err != nil {
		t.Fatal(err)
	}
	h := hub{hubConfig: c}
	relayOnly := true
	ice := h.ice(strings.Repeat("a", 16), &relayOnly)[0]
	for _, server := range ice.URLs {
		t.Run(server, func(t *testing.T) {
			pc, err := webrtc.NewPeerConnection(webrtc.Configuration{ICETransportPolicy: webrtc.ICETransportPolicyRelay,
				ICEServers: []webrtc.ICEServer{{URLs: []string{server}, Username: ice.Username, Credential: ice.Credential}}})
			if err != nil {
				t.Fatal(err)
			}
			defer pc.Close()
			if _, err := pc.CreateDataChannel("opencot", nil); err != nil {
				t.Fatal(err)
			}
			offer, err := pc.CreateOffer(nil)
			if err != nil {
				t.Fatal(err)
			}
			gathered := webrtc.GatheringCompletePromise(pc)
			if err := pc.SetLocalDescription(offer); err != nil {
				t.Fatal(err)
			}
			select {
			case <-gathered:
			case <-time.After(15 * time.Second):
				t.Fatal("public TURN gathering timed out")
			}
			if !strings.Contains(pc.LocalDescription().SDP, "typ relay") {
				t.Fatal("public TURN did not allocate a relay")
			}
		})
	}
}

func TestConversationFramesOverDirectAndTURN(t *testing.T) {
	for _, relay := range []bool{false, true} {
		name := "direct"
		if relay {
			name = "relay"
		}
		t.Run(name, func(t *testing.T) {
			configuration := webrtc.Configuration{}
			var ice []iceServer
			if relay {
				udp, err := net.ListenPacket("udp4", "127.0.0.1:0")
				if err != nil {
					t.Fatal(err)
				}
				const secret = "isolated-test-turn-secret"
				server, err := turn.NewServer(turn.ServerConfig{Realm: "test", LoggerFactory: logging.NewDefaultLoggerFactory(),
					AuthHandler:       turn.LongTermTURNRESTAuthHandler(secret, logging.NewDefaultLoggerFactory().NewLogger("test")),
					PacketConnConfigs: []turn.PacketConnConfig{{PacketConn: udp, RelayAddressGenerator: &turn.RelayAddressGeneratorStatic{RelayAddress: net.ParseIP("127.0.0.1"), Address: "127.0.0.1"}}}})
				if err != nil {
					udp.Close()
					t.Fatal(err)
				}
				t.Cleanup(func() { server.Close() })
				h := hub{hubConfig: hubConfig{TURN: []string{"turn:" + udp.LocalAddr().String() + "?transport=udp"}, TURNSecret: secret}}
				ice = h.ice(strings.Repeat("a", 16), &relay)
				configuration = webrtc.Configuration{ICETransportPolicy: webrtc.ICETransportPolicyRelay,
					ICEServers: []webrtc.ICEServer{{URLs: ice[0].URLs, Username: ice[0].Username, Credential: ice[0].Credential}}}
			}
			pc, err := webrtc.NewPeerConnection(configuration)
			if err != nil {
				t.Fatal(err)
			}
			defer pc.Close()
			channel, err := pc.CreateDataChannel("opencot", nil)
			if err != nil {
				t.Fatal(err)
			}
			answers := make(chan string, 1)
			signal := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				var body struct{ SDP string }
				_ = json.NewDecoder(r.Body).Decode(&body)
				answers <- body.SDP
				w.WriteHeader(204)
			}))
			defer signal.Close()
			const part = "恢复原会话"
			reply := `{"text":"` + strings.Repeat(part, 2000) + `"}`
			hold := make(chan struct{})
			bridge := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Header.Get("X-OpenCoT-Peer") != "test-grant" {
					w.WriteHeader(403)
					return
				}
				var req struct{ Action, Session string }
				_ = json.NewDecoder(r.Body).Decode(&req)
				if req.Session == "saturated" {
					if req.Action != "receipt" {
						select {
						case <-hold:
						case <-r.Context().Done():
						}
					}
					io.WriteString(w, `{"state":"accepted"}`)
					return
				}
				io.WriteString(w, reply)
			}))
			defer bridge.Close()
			defer close(hold)
			opened := make(chan struct{})
			channel.OnOpen(func() { close(opened) })
			frames := make(chan peerFrame, 12)
			channel.OnMessage(func(m webrtc.DataChannelMessage) {
				var frame peerFrame
				if json.Unmarshal(m.Data, &frame) == nil {
					frames <- frame
				}
			})
			description, err := pc.CreateOffer(nil)
			if err != nil {
				t.Fatal(err)
			}
			gathered := webrtc.GatheringCompletePromise(pc)
			if err := pc.SetLocalDescription(description); err != nil {
				t.Fatal(err)
			}
			select {
			case <-gathered:
			case <-time.After(9 * time.Second):
				t.Fatal("ICE gathering timed out")
			}
			if relay && !strings.Contains(pc.LocalDescription().SDP, "typ relay") {
				t.Fatal("no relay candidate gathered")
			}
			c := agentConfig{enrollment: testEnrollment, Signal: signal.URL, Bridge: bridge.URL}
			agent, err := c.answer(context.Background(), offer{ID: randomHex(16), SDP: pc.LocalDescription().SDP, Grant: "test-grant", ICE: ice, RelayOnly: relay})
			if err != nil {
				t.Fatal(err)
			}
			defer agent.Close()
			if err := pc.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeAnswer, SDP: <-answers}); err != nil {
				t.Fatal(err)
			}
			select {
			case <-opened:
			case <-time.After(12 * time.Second):
				t.Fatal("data channel did not open")
			}
			id := randomHex(16)
			if err := channel.SendText(`{"id":"` + id + `","body":{"action":"receipt"}}`); err != nil {
				t.Fatal(err)
			}
			var got strings.Builder
			timeout := time.After(10 * time.Second)
			for {
				select {
				case frame := <-frames:
					if frame.ID != id || frame.Status != 200 {
						t.Fatal("unexpected response frame")
					}
					got.Write(frame.Chunk)
					if frame.Last {
						if got.String() != reply {
							t.Fatal("response was altered in transit")
						}
						if path := peerPath(agent); path != name {
							t.Fatalf("agent reported %q, want %q", path, name)
						}
						if os.Getenv("OPENCOT_TEST_SLOW_PEER") == "1" {
							serial := measureSlowChannel(t, agent.channel.Load(), frames, true)
							priority := measureSlowChannel(t, agent.channel.Load(), frames, false)
							if priority >= serial {
								t.Fatal("short frames did not improve")
							}
						}
						testSaturatedReceipt(t, channel, frames)
						return
					}
				case <-timeout:
					t.Fatal("response did not finish")
				}
			}
		})
	}
}
