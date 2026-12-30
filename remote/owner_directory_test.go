// SPDX-License-Identifier: MIT
package main

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

const (
	directoryAlice = "01234567-0123-4123-8123-012345678901"
	directoryBob   = "11234567-0123-4123-8123-012345678901"
	directoryEmpty = "21234567-0123-4123-8123-012345678901"
	directoryKey   = "isolated-test-directory-read-credential"
)

func directoryHub(t *testing.T) (*hub, string) {
	t.Helper()
	dir := t.TempDir()
	t.Setenv("CREDENTIALS_DIRECTORY", dir)
	if err := os.WriteFile(filepath.Join(dir, "agent-directory-token"), []byte(directoryKey+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	h := &hub{
		hubConfig: hubConfig{
			enrollment: enrollment{strings.Repeat("z", 25) + "a", directoryAlice, strings.Repeat("4", 64)},
			Listen:     "127.0.0.1:28198", Domain: "agent.dev.test", DevOrigin: "https://dev.test", UI: "ui",
		},
		devHost: "dev.test", opsToken: strings.Repeat("1", 64),
	}
	return h, dir
}

func directoryGET(h *hub, account string) *http.Request {
	r := httptest.NewRequest("GET", "http://"+h.Listen+ownerDirectoryPath, nil)
	r.RemoteAddr = "127.0.0.1:42900"
	r.Header.Set("Authorization", "Bearer "+directoryKey)
	r.Header.Set("X-Oct-Account-ID", account)
	return r
}

func TestOwnerDirectoryOnlyReturnsEnrolledLinks(t *testing.T) {
	h, dir := directoryHub(t)
	mine := enrollment{strings.Repeat("a", 26), directoryAlice, strings.Repeat("2", 64)}
	other := enrollment{strings.Repeat("b", 25) + "a", directoryBob, strings.Repeat("3", 64)}
	newAgent := enrollment{strings.Repeat("c", 25) + "a", directoryAlice, strings.Repeat("5", 64)}
	file := filepath.Join(dir, "registry.json")
	save := func(name string, v any) []byte {
		t.Helper()
		b, err := json.Marshal(v)
		if err != nil {
			t.Fatal(err)
		}
		if err = os.WriteFile(name, b, 0o600); err != nil {
			t.Fatal(err)
		}
		return b
	}
	before := save(file, map[string]enrollment{mine.Agent: mine, other.Agent: other})
	save(filepath.Join(dir, "remote-directory-labels"), map[string]string{
		h.Agent: "默认实例", mine.Agent: " 维特 ", other.Agent: " not\nprintable ", newAgent.Agent: "维特",
	})
	router, err := h.instanceRoutes(file)
	if err != nil {
		t.Fatal(err)
	}
	want := func(account, agents string) {
		t.Helper()
		w := httptest.NewRecorder()
		router.ServeHTTP(w, directoryGET(h, account))
		if w.Code != 200 || w.Header().Get("Cache-Control") != "no-store" || strings.TrimSpace(w.Body.String()) != `{"agents":[`+agents+`]}` {
			t.Fatalf("unexpected directory result, status %d", w.Code)
		}
	}
	items := `{"remoteUid":"` + h.Agent + `","label":"默认实例"},{"remoteUid":"` + mine.Agent + `","label":"维特"}`
	want(directoryAlice, items)
	want(directoryBob, `{"remoteUid":"`+other.Agent+`"}`)
	want(directoryEmpty, "")
	if after, err := os.ReadFile(file); err != nil || !bytes.Equal(before, after) {
		t.Fatal("listing changed original enrollment data")
	}
	reg := router.(*instanceRegistry)
	reg.pending[newAgent.Agent] = linkApproval{newAgent.Owner, offerDigest(newAgent.Secret), time.Now().Add(time.Minute)}
	want(directoryAlice, items)
	b, _ := json.Marshal(newAgent)
	w := httptest.NewRecorder()
	router.ServeHTTP(w, httptest.NewRequest("POST", h.DevOrigin+"/remote/link/finish", bytes.NewReader(b)))
	if w.Code != 204 {
		t.Fatal("failed to finish enrollment")
	}
	items += `,{"remoteUid":"` + newAgent.Agent + `","label":"维特"}`
	want(directoryAlice, items)
	router, err = h.instanceRoutes(file)
	if err != nil {
		t.Fatal(err)
	}
	want(directoryAlice, items)
	for _, id := range []string{h.Agent, mine.Agent, newAgent.Agent} {
		w := httptest.NewRecorder()
		router.ServeHTTP(w, httptest.NewRequest("GET", "https://"+h.Domain+"/"+id, nil))
		if w.Code != 200 {
			t.Fatal("phone link stopped working")
		}
	}
}

func TestOwnerDirectoryRequiresAuthenticatedLoopback(t *testing.T) {
	h, _ := directoryHub(t)
	router, err := h.instanceRoutes("")
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name   string
		code   int
		change func(*http.Request)
	}{
		{"portal", 404, func(r *http.Request) { r.Host = h.devHost }},
		{"phone", 404, func(r *http.Request) { r.Host = h.Domain }},
		{"nonlocal", 404, func(r *http.Request) { r.RemoteAddr = "192.0.2.1:7777" }},
		{"proxied", 404, func(r *http.Request) { r.Header.Set("X-Forwarded-For", "192.0.2.1") }},
		{"origin", 404, func(r *http.Request) { r.Header.Set("Origin", h.DevOrigin) }},
		{"verb", 404, func(r *http.Request) { r.Method = http.MethodPost }},
		{"unauthorized", 403, func(r *http.Request) { r.Header.Del("Authorization") }},
		{"ops", 403, func(r *http.Request) { r.Header.Set("Authorization", "Bearer "+h.opsToken) }},
		{"enrollment", 403, func(r *http.Request) { r.Header.Set("Authorization", "Bearer "+h.Secret) }},
		{"ambiguous auth", 403, func(r *http.Request) { r.Header.Add("Authorization", "more") }},
		{"missing account", 400, func(r *http.Request) { r.Header.Del("X-Oct-Account-ID") }},
		{"ambiguous account", 400, func(r *http.Request) { r.Header.Add("X-Oct-Account-ID", directoryBob) }},
		{"invalid UUID", 400, func(r *http.Request) { r.Header.Set("X-Oct-Account-ID", h.Agent) }},
		{"query", 400, func(r *http.Request) { r.URL.RawQuery = "owner=" + directoryBob }},
	} {
		t.Run(tc.name, func(t *testing.T) {
			r := directoryGET(h, directoryAlice)
			tc.change(r)
			w := httptest.NewRecorder()
			router.ServeHTTP(w, r)
			if w.Code != tc.code || strings.Contains(w.Body.String(), h.Agent) || w.Header().Get("Cache-Control") != "no-store" {
				t.Fatalf("directory expected denial %d, got %d", tc.code, w.Code)
			}
		})
	}
}

func TestOwnerDirectoryRecordsOnlyAuthenticatedPollsPerInstance(t *testing.T) {
	h, dir := directoryHub(t)
	secondary := enrollment{strings.Repeat("b", 25) + "a", directoryAlice, strings.Repeat("2", 64)}
	file := filepath.Join(dir, "registry.json")
	data, _ := json.Marshal(map[string]enrollment{secondary.Agent: secondary})
	if err := os.WriteFile(file, data, 0o600); err != nil {
		t.Fatal(err)
	}
	open := func(primary *hub) *instanceRegistry {
		t.Helper()
		router, err := primary.instanceRoutes(file)
		if err != nil {
			t.Fatal(err)
		}
		return router.(*instanceRegistry)
	}
	reg := open(h)
	signals := func() (int64, int64) {
		t.Helper()
		w := httptest.NewRecorder()
		reg.ServeHTTP(w, directoryGET(h, directoryAlice))
		var result struct{ Agents []directoryAgent }
		if w.Code != 200 || json.Unmarshal(w.Body.Bytes(), &result) != nil || len(result.Agents) != 2 {
			t.Fatal("expected two owned agents")
		}
		return result.Agents[0].LastSignalAt, result.Agents[1].LastSignalAt
	}
	poll := func(id, key string, expected int) {
		t.Helper()
		w := httptest.NewRecorder()
		r := httptest.NewRequest("GET", h.DevOrigin+"/remote/agent/"+id+"/offer", nil)
		r.Header.Set("Authorization", "Bearer "+key)
		reg.ServeHTTP(w, r)
		if w.Code != expected {
			t.Fatalf("poll returned %d, wanted %d", w.Code, expected)
		}
	}
	start := time.Now().Unix()
	poll(secondary.Agent, h.Secret, 403)
	if a, b := signals(); a != 0 || b != 0 {
		t.Fatal("invalid poll changed observed signal")
	}
	for _, endpoint := range reg.handlers {
		endpoint.hub.peers = map[string]*exchange{"ready": {deadline: time.Now().Add(time.Minute)}}
	}
	poll(secondary.Agent, secondary.Secret, 200)
	a, b := signals()
	if a != 0 || b < start || b > time.Now().Unix() {
		t.Fatal("secondary poll did not remain isolated")
	}
	poll(h.Agent, h.Secret, 200)
	if c, d := signals(); c < start || c > time.Now().Unix() || d != b {
		t.Fatal("primary poll did not remain isolated")
	}
	reg = open(&hub{hubConfig: h.hubConfig, devHost: h.devHost})
	if a, b := signals(); a != 0 || b != 0 {
		t.Fatal("signal observations must not survive a restart")
	}
}

func TestOwnerDirectorySingleModeAndOptionalCredentials(t *testing.T) {
	h, dir := directoryHub(t)
	for _, key := range []string{directoryKey, "short", h.opsToken, ""} {
		if err := os.WriteFile(filepath.Join(dir, "agent-directory-token"), []byte(key), 0o600); err != nil {
			t.Fatal(err)
		}
		router, err := h.instanceRoutes("")
		if err != nil {
			t.Fatal(err)
		}
		w := httptest.NewRecorder()
		r := directoryGET(h, directoryAlice)
		r.Header.Set("Authorization", "Bearer "+key)
		router.ServeHTTP(w, r)
		if key == directoryKey {
			if w.Code != 200 || strings.TrimSpace(w.Body.String()) != `{"agents":[{"remoteUid":"`+h.Agent+`"}]}` {
				t.Fatal("primary instance unavailable without optional labels")
			}
		} else if w.Code != 404 {
			t.Fatal("directory enabled with absent, weak, or shared credential")
		}
		for path, status := range map[string]int{"https://" + h.Domain + "/" + h.Agent: 200, h.DevOrigin + "/remote/link": 404} {
			w = httptest.NewRecorder()
			router.ServeHTTP(w, httptest.NewRequest("GET", path, nil))
			if w.Code != status {
				t.Fatal("single-instance mode changed")
			}
		}
	}
}
