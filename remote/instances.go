// SPDX-License-Identifier: MIT
package main

import (
	"crypto/hmac"
	"encoding/json"
	"errors"
	"net/http"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"sync"
	"time"
)

// Only the legacy instance is configured in hub.json. Every other instance
// gets a private offer queue, grant key and owner. Route statistics are shared.
type instanceRegistry struct {
	mu         sync.RWMutex
	primary    *hub
	file       string
	entries    map[string]enrollment
	handlers   map[string]*instanceEndpoint
	pending    map[string]linkApproval
	directory  ownerDirectory
	usageToken string
}

type instanceEndpoint struct {
	http.Handler
	hub *hub
}

type linkApproval struct {
	owner, challenge string
	until            time.Time
}

func (h *hub) instanceRoutes(file string) (http.Handler, error) {
	reg := &instanceRegistry{
		primary: h, file: file, directory: loadOwnerDirectory(h.opsToken),
		handlers: map[string]*instanceEndpoint{h.Agent: {h.routes(), h}},
	}
	reg.usageToken = readOwnerCredential("usage-verifier-token", h.opsToken, reg.directory.token)
	if file == "" {
		return reg, nil
	}
	reg.entries = map[string]enrollment{}
	reg.pending = map[string]linkApproval{}
	f, err := os.Open(file)
	if err == nil {
		defer f.Close()
		if err = readJSON(f, 8<<20, &reg.entries); err != nil || reg.entries == nil {
			return nil, errors.New("invalid instance registry")
		}
		for id, e := range reg.entries {
			if !e.valid() || e.Agent != id || id == h.Agent {
				return nil, errors.New("invalid agent in registry")
			}
			reg.handlers[id] = reg.handler(e)
		}
	} else if !os.IsNotExist(err) {
		return nil, err
	}
	return reg, nil
}

func (reg *instanceRegistry) handler(e enrollment) *instanceEndpoint {
	base := reg.primary
	c := base.hubConfig
	c.enrollment = e
	h := &hub{hubConfig: c, devHost: base.devHost, notify: make(chan struct{}), peers: map[string]*exchange{}, stats: base.stats}
	return &instanceEndpoint{h.routes(), h}
}

func (reg *instanceRegistry) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	h := reg.primary
	if r.URL.Path == ownerDirectoryPath {
		reg.listOwnerAgents(w, r)
		return
	}
	if r.URL.Path == usageVerificationPath {
		reg.verifyUsage(w, r)
		return
	}
	if reg.file == "" {
		// Single-instance deployments still have no enrollment endpoints.
		reg.handlers[h.Agent].ServeHTTP(w, r)
		return
	}
	id := h.Agent
	if r.Host == h.devHost {
		parts := strings.Split(r.URL.Path, "/")
		if len(parts) >= 3 && parts[1] == "remote" {
			if parts[2] == "link" || parts[2] == "link.js" {
				w.Header().Set("Cache-Control", "no-store")
				w.Header().Set("Referrer-Policy", "no-referrer")
				w.Header().Set("X-Content-Type-Options", "nosniff")
				w.Header().Set("Content-Security-Policy", "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
				switch r.Method + " " + r.URL.Path {
				case "GET /remote/link":
					http.ServeFile(w, r, filepath.Join(h.UI, "link.html"))
				case "GET /remote/link.js":
					http.ServeFile(w, r, filepath.Join(h.UI, "link.js"))
				case "POST /remote/link/approve":
					reg.approve(w, r)
				case "POST /remote/link/finish":
					reg.finish(w, r)
				default:
					reject(w, 404)
				}
				return
			}
			if (parts[2] == "client" || parts[2] == "agent") && len(parts) > 3 {
				id = parts[3]
			}
		}
	} else if r.Host == h.Domain {
		// The shared host serves the page and browser signaling only.
		// Authorization and Agent enrollment stay on the portal.
		parts := strings.Split(r.URL.EscapedPath(), "/")
		switch {
		case len(parts) >= 2 && agentIDPattern.MatchString(parts[1]):
			id = parts[1]
		case len(parts) >= 5 && parts[1] == "remote" && parts[2] == "client":
			id = parts[3]
		case len(parts) == 3 && parts[1] == "remote" && (parts[2] == "connect.js" || parts[2] == "remote-chat.js" || parts[2] == "style.css"):
			// Shared static files come from the primary UI directory.
		default:
			reject(w, 404)
			return
		}
	} else if r.Host != h.Listen {
		reject(w, 404)
		return
	}
	reg.mu.RLock()
	handler := reg.handlers[id]
	reg.mu.RUnlock()
	if handler == nil {
		reject(w, 404)
		return
	}
	handler.ServeHTTP(w, r)
}

var digestPattern = regexp.MustCompile("^[0-9a-f]{64}$")

// The browser sees only a challenge and an owner check in the URL fragment.
// A verified portal cookie authorizes one challenge. Only the local daemon
// can finish by presenting the secret, which never enters browser storage.
func (reg *instanceRegistry) approve(w http.ResponseWriter, r *http.Request) {
	if r.Header.Get("Origin") != reg.primary.DevOrigin {
		reject(w, 403)
		return
	}
	var in struct{ Agent, Challenge, Account string }
	if readJSON(r.Body, 512, &in) != nil || !agentIDPattern.MatchString(in.Agent) || !digestPattern.MatchString(in.Challenge) {
		reject(w, 400)
		return
	}
	owner := reg.primary.currentOwner(r)
	if owner == "" {
		reject(w, 401)
		return
	}
	if len(owner) > 128 || in.Account != offerDigest(in.Agent+"\n"+owner) {
		reject(w, 403)
		return
	}
	reg.mu.Lock()
	defer reg.mu.Unlock()
	if reg.handlers[in.Agent] != nil {
		reject(w, 409)
		return
	}
	now := time.Now()
	count := 0
	for _, existing := range reg.entries {
		if existing.Owner == owner {
			count++
		}
	}
	for id, p := range reg.pending {
		if now.After(p.until) {
			delete(reg.pending, id)
			continue
		}
		if id == in.Agent {
			if p.owner == owner && p.challenge == in.Challenge {
				w.WriteHeader(204)
			} else {
				reject(w, 409)
			}
			return
		}
		if p.owner == owner {
			count++
		}
	}
	if count >= 129 || len(reg.pending) >= 1024 || len(reg.entries) >= 12000 {
		reject(w, 429)
		return
	}
	reg.pending[in.Agent] = linkApproval{owner, in.Challenge, now.Add(5 * time.Minute)}
	w.WriteHeader(204)
}

func (reg *instanceRegistry) finish(w http.ResponseWriter, r *http.Request) {
	var e enrollment
	if r.Header.Get("Origin") != "" || readJSON(r.Body, 512, &e) != nil || !e.valid() || !digestPattern.MatchString(e.Secret) {
		reject(w, 400)
		return
	}
	reg.mu.Lock()
	defer reg.mu.Unlock()
	if old, ok := reg.entries[e.Agent]; ok && old.Owner == e.Owner && hmac.Equal([]byte(old.Secret), []byte(e.Secret)) {
		w.WriteHeader(204)
		return
	}
	p, ok := reg.pending[e.Agent]
	if !ok || p.owner != e.Owner || time.Now().After(p.until) || reg.handlers[e.Agent] != nil ||
		!hmac.Equal([]byte(p.challenge), []byte(offerDigest(e.Secret))) {
		reject(w, 403)
		return
	}
	reg.entries[e.Agent] = e
	if err := reg.save(); err != nil {
		delete(reg.entries, e.Agent)
		reject(w, 503)
		return
	}
	reg.handlers[e.Agent] = reg.handler(e)
	delete(reg.pending, e.Agent)
	w.WriteHeader(204)
}

func (reg *instanceRegistry) save() error {
	tmp, err := os.CreateTemp(filepath.Dir(reg.file), ".pending-agents-")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	if err = json.NewEncoder(tmp).Encode(reg.entries); err == nil {
		err = tmp.Sync()
	}
	closeErr := tmp.Close()
	if err != nil {
		return err
	}
	if closeErr != nil {
		return closeErr
	}
	return os.Rename(tmp.Name(), reg.file)
}
