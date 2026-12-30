// SPDX-License-Identifier: MIT
package main

import (
	"crypto/hmac"
	"crypto/sha1"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

const connectionLifetime = 10 * time.Minute
const opsMetricsPath = "/internal/ops/metrics"

type hubConfig struct {
	enrollment
	Listen      string   `json:"listen"`
	DevOrigin   string   `json:"devOrigin"`
	Domain      string   `json:"domain"`
	SessionsURL string   `json:"sessionsURL"`
	UI          string   `json:"ui"`
	STUN        []string `json:"stun"`
	TURN        []string `json:"turn"`
	TURNSecret  string   `json:"turnSecret"`
	RoutesFile  string   `json:"routesFile,omitempty"`
	TURNMetrics string   `json:"turnMetrics,omitempty"`
}

type iceServer struct {
	URLs       []string `json:"urls"`
	Username   string   `json:"username,omitempty"`
	Credential string   `json:"credential,omitempty"`
}

type webSession struct {
	AccountID string
	Name      string
	UID       string
	Current   bool
	Expiry    time.Time
}

type offer struct {
	ID        string      `json:"id"`
	Check     bool        `json:"check,omitempty"`
	SDP       string      `json:"sdp"`
	Grant     string      `json:"grant"`
	ICE       []iceServer `json:"ice"`
	RelayOnly bool        `json:"relayOnly,omitempty"`
}

type exchange struct {
	offer
	device, answer string
	started        time.Time
	expiry         *time.Timer
	deadline       time.Time
	claimed        bool
	reported       bool
}

type hub struct {
	hubConfig
	devHost      string
	mu           sync.Mutex
	notify       chan struct{}
	peers        map[string]*exchange
	guests       guestQueue
	stats        *routeStats
	opsToken     string
	lastSignalAt atomic.Int64
}

func runHub(c hubConfig) error {
	u, err := url.Parse(c.DevOrigin)
	upstream, upstreamErr := url.Parse(c.SessionsURL)
	if !c.valid() || err != nil || u.Scheme != "https" || u.Host == "" || c.DevOrigin != "https://"+u.Host ||
		upstreamErr != nil || upstream.Scheme != "http" || upstream.Hostname() != "127.0.0.1" || upstream.Path != "/api/sessions" ||
		c.Domain == "" || c.UI == "" || len(c.STUN) == 0 || len(c.TURN) == 0 || len(c.TURNSecret) < 32 {
		return errors.New("incomplete hub configuration")
	}
	host, _, err := net.SplitHostPort(c.Listen)
	if err != nil || host != "127.0.0.1" {
		return errors.New("hub must listen on loopback")
	}
	h := &hub{hubConfig: c, devHost: u.Host, notify: make(chan struct{}), peers: make(map[string]*exchange), opsToken: readOpsToken()}
	if c.RoutesFile != "" {
		h.stats, err = openRouteStats(c.RoutesFile)
		if err != nil {
			log.Printf("open remote route statistics: %v", err)
		}
	}
	handler, err := h.instanceRoutes(os.Getenv("OPENCOT_REMOTE_REGISTRY"))
	if err != nil {
		return err
	}
	s := &http.Server{Addr: c.Listen, Handler: handler, ReadHeaderTimeout: 5 * time.Second, ReadTimeout: 10 * time.Second, WriteTimeout: 21 * time.Second, IdleTimeout: 40 * time.Second, MaxHeaderBytes: 16 << 10}
	return s.ListenAndServe()
}

func (h *hub) routes() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /{agent}", h.page)
	mux.HandleFunc("GET /{agent}/{$}", h.page)
	for _, name := range []string{"connect.js", "remote-chat.js", "style.css"} {
		mux.HandleFunc("GET /remote/"+name, func(w http.ResponseWriter, r *http.Request) {
			http.ServeFile(w, r, filepath.Join(h.UI, name))
		})
	}
	mux.HandleFunc("POST /remote/client/{agent}/auth", h.auth)
	mux.HandleFunc("OPTIONS /remote/client/{agent}/auth", h.auth)
	mux.HandleFunc("POST /remote/client/{agent}/offer", h.makeOffer)
	mux.HandleFunc("GET /remote/client/{agent}/answer/{id}", h.getAnswer)
	mux.HandleFunc("POST /remote/client/{agent}/path/{id}", h.reportPath)
	mux.HandleFunc("GET "+opsMetricsPath, h.opsMetrics)
	mux.HandleFunc("GET /remote/agent/{agent}/offer", h.getOffer)
	mux.HandleFunc("POST /remote/agent/{agent}/guest-check/{id}", h.finishGuestCheck)
	mux.HandleFunc("POST /remote/agent/{agent}/answer/{id}", h.setAnswer)
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Cache-Control", "no-store")
		w.Header().Set("X-Content-Type-Options", "nosniff")
		w.Header().Set("Referrer-Policy", "no-referrer")
		w.Header().Set("Content-Security-Policy", "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self' "+h.DevOrigin+"; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
		if r.URL.Path == opsMetricsPath && r.Host == h.Listen {
			mux.ServeHTTP(w, r)
			return
		}
		if r.Host != h.devHost && r.Host != h.Domain {
			reject(w, 404)
			return
		}
		mux.ServeHTTP(w, r)
	})
}

func (h *hub) page(w http.ResponseWriter, r *http.Request) {
	path := r.URL.EscapedPath()
	if r.Host != h.Domain || (path != "/"+h.Agent && path != "/"+h.Agent+"/") {
		reject(w, 404)
		return
	}
	http.ServeFile(w, r, filepath.Join(h.UI, "index.html"))
}

func (h *hub) ice(device string, relayOnly *bool) []iceServer {
	stun := iceServer{URLs: h.STUN}
	if relayOnly != nil && !*relayOnly {
		return []iceServer{stun}
	}
	// coturn's REST credentials use HMAC-SHA1 with the configured TURN secret.
	user := fmt.Sprintf("%d:%s", time.Now().Add(25*time.Minute).Unix(), device)
	sig := hmac.New(sha1.New, []byte(h.TURNSecret))
	sig.Write([]byte(user))
	turn := iceServer{URLs: h.TURN, Username: user, Credential: base64.StdEncoding.EncodeToString(sig.Sum(nil))}
	if relayOnly != nil {
		return []iceServer{turn}
	}
	// Tabs opened before transport selection was added can still request both.
	return []iceServer{stun, turn}
}

func (h *hub) currentOwner(r *http.Request) string {
	return h.currentSession(r).AccountID
}

func (h *hub) currentSession(r *http.Request) webSession {
	cookie, err := r.Cookie("__Host-oct")
	if err != nil || cookie.Value == "" {
		return webSession{}
	}
	upstream, err := http.NewRequestWithContext(r.Context(), http.MethodGet, h.SessionsURL, nil)
	if err != nil {
		return webSession{}
	}
	upstream.AddCookie(cookie)
	response, err := httpClient.Do(upstream)
	if err != nil {
		return webSession{}
	}
	defer response.Body.Close()
	var sessions []webSession
	if response.StatusCode != 200 || json.NewDecoder(io.LimitReader(response.Body, 128<<10)).Decode(&sessions) != nil {
		return webSession{}
	}
	var current webSession
	for _, session := range sessions {
		if session.Current {
			if current.Current || !session.Expiry.After(time.Now()) {
				return webSession{}
			}
			current = session
		}
	}
	return current
}

func (h *hub) auth(w http.ResponseWriter, r *http.Request) {
	origin := r.Header.Get("Origin")
	if r.Host != h.devHost || r.PathValue("agent") != h.Agent ||
		(origin != h.DevOrigin && origin != "https://"+h.Domain) {
		reject(w, 403)
		return
	}
	w.Header().Set("Vary", "Origin")
	w.Header().Set("Access-Control-Allow-Origin", r.Header.Get("Origin"))
	w.Header().Set("Access-Control-Allow-Credentials", "true")
	if r.Method == http.MethodOptions {
		w.Header().Set("Access-Control-Allow-Headers", "Content-Type")
		w.Header().Set("Access-Control-Allow-Methods", "POST")
		w.WriteHeader(204)
		return
	}
	var body struct {
		Device    string `json:"device"`
		RelayOnly *bool  `json:"relayOnly"`
	}
	if readJSON(r.Body, 256, &body) != nil || !requestPattern.MatchString(body.Device) {
		reject(w, 400)
		return
	}
	session := h.currentSession(r)
	if session.AccountID == "" || h.Owner == "" {
		reject(w, 401)
		return
	}
	if session.AccountID != h.Owner {
		h.guestAuth(w, r, session, body.Device, body.RelayOnly)
		return
	}
	mac := hmac.New(sha256.New, []byte(h.Secret))
	mac.Write([]byte("device:" + body.Device))
	device := fmt.Sprintf("%x", mac.Sum(nil)[:8])
	g := grant{Kind: "browser", Agent: h.Agent, Owner: h.Owner, Device: device, Until: time.Now().Add(time.Minute).Unix()}
	writeJSON(w, 200, map[string]any{"token": h.token(g), "device": device, "ice": h.ice(device, body.RelayOnly), "phoneVersion": 1})
}

func (h *hub) browser(w http.ResponseWriter, r *http.Request) (grant, bool) {
	g, err := h.verify(bearer(r), "browser")
	if err != nil {
		g, err = h.verify(bearer(r), "guest-browser")
	}
	if r.PathValue("agent") != h.Agent || err != nil || (r.Method == http.MethodPost && r.Header.Get("Origin") != "https://"+r.Host) {
		reject(w, 403)
		return grant{}, false
	}
	return g, true
}

func (h *hub) agentRequest(w http.ResponseWriter, r *http.Request) bool {
	if r.Host != h.devHost || r.PathValue("agent") != h.Agent || !hmac.Equal([]byte(bearer(r)), []byte(h.Secret)) {
		reject(w, 403)
		return false
	}
	return true
}

func cleanSDP(data string) bool { return len(data) < 48<<10 && strings.HasPrefix(data, "v=0\r\n") }

func (h *hub) prune() {
	now := time.Now()
	for id, p := range h.peers {
		if !now.Before(p.deadline) {
			if p.answer == "" {
				h.recordNegotiation(p, negotiationCounts{AnswerTimeouts: 1})
			}
			delete(h.peers, id)
		}
	}
}

func (h *hub) makeOffer(w http.ResponseWriter, r *http.Request) {
	g, ok := h.browser(w, r)
	if !ok {
		return
	}
	var body struct {
		SDP       string `json:"sdp"`
		RelayOnly bool   `json:"relayOnly"`
	}
	if readJSON(r.Body, 50<<10, &body) != nil || !cleanSDP(body.SDP) {
		reject(w, 400)
		return
	}
	id := randomHex(16)
	peerGrant := grant{Kind: "peer", Agent: h.Agent, Owner: h.Owner, Device: g.Device, ID: id, Offer: offerDigest(body.SDP), Until: time.Now().Add(connectionLifetime).Unix()}
	h.mu.Lock()
	h.prune()
	if g.Kind == "guest-browser" {
		if !h.guests.take(g.ID) {
			h.mu.Unlock()
			reject(w, http.StatusForbidden)
			return
		}
		peerGrant.Kind = "guest-peer"
		peerGrant.Subject = g.Subject
		peerGrant.ServiceID = g.ServiceID
	}
	for k, pending := range h.peers {
		if pending.device == g.Device {
			if pending.expiry != nil {
				pending.expiry.Stop()
			}
			if pending.answer == "" {
				h.recordNegotiation(pending, negotiationCounts{Superseded: 1})
			}
			delete(h.peers, k)
		}
	}
	if len(h.peers) >= 32 || (g.Kind == "guest-browser" && len(h.peers) >= 24) {
		h.mu.Unlock()
		reject(w, 429)
		return
	}
	now := time.Now()
	p := &exchange{offer: offer{ID: id, SDP: body.SDP, Grant: h.token(peerGrant), ICE: h.ice(g.Device, &body.RelayOnly), RelayOnly: body.RelayOnly}, device: g.Device, started: now, deadline: now.Add(40 * time.Second)}
	h.peers[id] = p
	if h.stats != nil && h.stats.remote != nil {
		delta := negotiationCounts{Attempts: 1}
		if body.RelayOnly {
			delta.RelayAttempts = 1
		}
		h.recordNegotiation(p, delta)
		// An offline Agent may never poll again. Count unanswered deadlines
		// independently of any future browser or Agent traffic.
		p.expiry = time.AfterFunc(time.Until(p.deadline), func() {
			h.mu.Lock()
			defer h.mu.Unlock()
			h.prune()
		})
	}
	close(h.notify)
	h.notify = make(chan struct{})
	h.mu.Unlock()
	writeJSON(w, 202, map[string]string{"id": id})
}

func (h *hub) getOffer(w http.ResponseWriter, r *http.Request) {
	if !h.agentRequest(w, r) {
		return
	}
	// Observe an authenticated signaling poll, not an active chat or ICE path.
	h.lastSignalAt.Store(time.Now().Unix())
	canCheck := r.Header.Get(guestHeader) == "1"
	timeout := time.NewTimer(12 * time.Second)
	defer timeout.Stop()
	for {
		h.mu.Lock()
		h.prune()
		h.guests.observe(canCheck)
		for _, pending := range h.peers {
			if !pending.claimed {
				pending.claimed = true
				copy := pending.offer
				h.mu.Unlock()
				writeJSON(w, 200, copy)
				return
			}
		}
		if canCheck {
			if check, ok := h.guests.claim(); ok {
				h.mu.Unlock()
				writeJSON(w, http.StatusOK, check)
				return
			}
		}
		wake := h.notify
		h.mu.Unlock()
		select {
		case <-wake:
		case <-timeout.C:
			w.WriteHeader(204)
			return
		case <-r.Context().Done():
			return
		}
	}
}

func (h *hub) setAnswer(w http.ResponseWriter, r *http.Request) {
	if !h.agentRequest(w, r) {
		return
	}
	var body struct {
		SDP string `json:"sdp"`
	}
	if readJSON(r.Body, 50<<10, &body) != nil || !cleanSDP(body.SDP) {
		reject(w, 400)
		return
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	p := h.peers[r.PathValue("id")]
	now := time.Now()
	if p == nil || !p.claimed || p.answer != "" || !now.Before(p.deadline) {
		reject(w, 404)
		return
	}
	p.answer = body.SDP
	if p.expiry != nil {
		p.expiry.Stop()
	}
	h.recordNegotiation(p, negotiationCounts{Answers: 1, AnswerMsTotal: now.Sub(p.started).Milliseconds()})
	w.WriteHeader(204)
}

func (h *hub) getAnswer(w http.ResponseWriter, r *http.Request) {
	g, ok := h.browser(w, r)
	if !ok {
		return
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	p := h.peers[r.PathValue("id")]
	if p == nil || p.device != g.Device || time.Now().After(p.deadline) {
		reject(w, 404)
		return
	}
	if p.answer == "" {
		w.WriteHeader(204)
		return
	}
	writeJSON(w, 200, map[string]string{"sdp": p.answer})
}
