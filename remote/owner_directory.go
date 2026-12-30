// SPDX-License-Identifier: MIT
package main

import (
	"crypto/hmac"
	"log"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"
)

const ownerDirectoryPath = "/internal/owner/agents"

var directoryAccountID = regexp.MustCompile("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")

// Loaded once from systemd credentials. Optional names never change an
// enrollment, imply presence, or serve as proof of an account association.
type ownerDirectory struct {
	token  string
	labels map[string]string
}

type directoryAgent struct {
	RemoteUID    string              `json:"remoteUid"`
	Label        string              `json:"label,omitempty"`
	LastSignalAt int64               `json:"lastSignalAt,omitempty"`
	Remote24h    *negotiationSummary `json:"remote24h,omitempty"`
}

func (h *hub) directoryEntry(d ownerDirectory) directoryAgent {
	agent := directoryAgent{RemoteUID: h.Agent, Label: d.labels[h.Agent], LastSignalAt: h.lastSignalAt.Load()}
	if h.stats != nil {
		agent.Remote24h = h.stats.remote.summary(time.Now(), h.negotiationKey())
	}
	return agent
}

func readOwnerCredential(name string, other ...string) string {
	dir := os.Getenv("CREDENTIALS_DIRECTORY")
	if dir == "" {
		return ""
	}
	data, err := os.ReadFile(filepath.Join(dir, name))
	token := strings.TrimSpace(string(data))
	if err != nil || len(token) < 32 || strings.ContainsAny(token, "\r\n") {
		return ""
	}
	for _, v := range other {
		if v == token {
			return ""
		}
	}
	return token
}

func loadOwnerDirectory(metricsToken string) ownerDirectory {
	d := ownerDirectory{token: readOwnerCredential("agent-directory-token", metricsToken)}
	if d.token == "" {
		return d
	}
	f, err := os.Open(filepath.Join(os.Getenv("CREDENTIALS_DIRECTORY"), "remote-directory-labels"))
	if os.IsNotExist(err) {
		return d
	}
	if err != nil {
		log.Print("agent directory labels unavailable")
		return d
	}
	defer f.Close()
	var labels map[string]string
	if readJSON(f, 4<<20, &labels) != nil {
		log.Print("invalid agent directory labels")
		return d
	}
	for id, name := range labels {
		name = strings.TrimSpace(name)
		if !agentIDPattern.MatchString(id) || name == "" || utf8.RuneCountInString(name) > 64 ||
			strings.IndexFunc(name, func(r rune) bool { return !unicode.IsPrint(r) }) != -1 {
			delete(labels, id)
			continue
		}
		labels[id] = name
	}
	d.labels = labels
	return d
}

// Only an authenticated internal service may supply a verified owner UUID.
// Neither public virtual host can expose these routes through a local proxy.
func (reg *instanceRegistry) ownerService(w http.ResponseWriter, r *http.Request, method, path, token string) string {
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("X-Content-Type-Options", "nosniff")
	remote, _, err := net.SplitHostPort(r.RemoteAddr)
	if r.Host != reg.primary.Listen || err != nil || remote != "127.0.0.1" || token == "" ||
		r.Method != method || r.URL.EscapedPath() != path ||
		r.Header.Get("Origin") != "" || r.Header.Get("Forwarded") != "" || r.Header.Get("X-Forwarded-For") != "" {
		reject(w, http.StatusNotFound)
		return ""
	}
	if len(r.Header.Values("Authorization")) != 1 ||
		!hmac.Equal([]byte(r.Header.Get("Authorization")), []byte("Bearer "+token)) {
		reject(w, http.StatusForbidden)
		return ""
	}
	account := r.Header.Get("X-Oct-Account-ID")
	if len(r.Header.Values("X-Oct-Account-ID")) != 1 || !directoryAccountID.MatchString(account) ||
		r.URL.RawQuery != "" || (method == http.MethodGet && r.ContentLength != 0) {
		reject(w, http.StatusBadRequest)
		return ""
	}
	return account
}

func (reg *instanceRegistry) listOwnerAgents(w http.ResponseWriter, r *http.Request) {
	d := reg.directory
	account := reg.ownerService(w, r, http.MethodGet, ownerDirectoryPath, d.token)
	if account == "" {
		return
	}

	// Snapshot only matching instances under the registry lock. Pending
	// approvals are not enrollments. Never serialize enrollment credentials.
	agents := make([]directoryAgent, 0)
	if reg.primary.Owner == account {
		agents = append(agents, reg.primary.directoryEntry(d))
	}
	firstSecondary := len(agents)
	reg.mu.RLock()
	for id, e := range reg.entries {
		if e.Owner == account {
			agents = append(agents, reg.handlers[id].hub.directoryEntry(d))
		}
	}
	reg.mu.RUnlock()
	others := agents[firstSecondary:]
	sort.Slice(others, func(i, j int) bool { return others[i].RemoteUID < others[j].RemoteUID })
	writeJSON(w, http.StatusOK, struct {
		Agents []directoryAgent `json:"agents"`
	}{agents})
}
