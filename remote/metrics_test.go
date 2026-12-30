// SPDX-License-Identifier: MIT
package main

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestRouteMonitoringAuthenticatesAndCountsOncePerExchange(t *testing.T) {
	now := time.Now()
	file := filepath.Join(t.TempDir(), "routes.json")
	stats, err := openRouteStats(file)
	if err != nil {
		t.Fatal(err)
	}
	if err := stats.record(now.Add(-25*time.Hour), "relay"); err != nil {
		t.Fatal(err)
	}
	const device = "a123456789abcdef"
	h := &hub{
		hubConfig: hubConfig{enrollment: testEnrollment, Domain: "agent.portal.test", Listen: "127.0.0.1:28198"},
		stats:     stats,
		opsToken:  strings.Repeat("a", 64),
		peers: map[string]*exchange{
			"direct":  {device: device, deadline: now.Add(time.Minute), answer: "answer"},
			"relay":   {device: device, deadline: now.Add(time.Minute), answer: "answer"},
			"pending": {device: device, deadline: now.Add(time.Minute)},
			"other":   {device: "other", deadline: now.Add(time.Minute), answer: "answer"},
		},
	}
	base := "https://" + h.Domain
	endpoint := base + "/remote/client/" + h.Agent
	token := h.token(grant{Kind: "browser", Agent: h.Agent, Owner: h.Owner, Device: device, Until: now.Add(time.Minute).Unix()})
	handler := h.routes()
	for _, example := range []struct {
		method, path, body, token string
		status                    int
	}{
		{http.MethodGet, "/metrics", "", "", 404},
		{http.MethodPost, "/path/direct", `{"path":"direct"}`, "", 403},
		{http.MethodPost, "/path/pending", `{"path":"direct"}`, token, 404},
		{http.MethodPost, "/path/other", `{"path":"direct"}`, token, 404},
		{http.MethodPost, "/path/direct", `{"path":"unknown"}`, token, 400},
		{http.MethodPost, "/path/direct", `{"path":"direct"}`, token, 204},
		{http.MethodPost, "/path/direct", `{"path":"relay"}`, token, 204},
		{http.MethodPost, "/path/relay", `{"path":"relay"}`, token, 204},
		{http.MethodGet, "/metrics", "", token, 404},
	} {
		r := httptest.NewRequest(example.method, endpoint+example.path, strings.NewReader(example.body))
		r.Header.Set("Authorization", "Bearer "+example.token)
		r.Header.Set("Origin", base)
		w := httptest.NewRecorder()
		handler.ServeHTTP(w, r)
		if w.Code != example.status {
			t.Fatalf("%s %s returned %d, wanted %d", example.method, example.path, w.Code, example.status)
		}
	}
	for _, example := range []struct {
		host, remote, credential string
		status                   int
	}{
		{base, "127.0.0.1:3333", h.opsToken, 404},
		{"http://" + h.Listen, "198.51.100.1:3333", h.opsToken, 404},
		{"http://" + h.Listen, "127.0.0.1:3333", token, 403},
		{"http://" + h.Listen, "127.0.0.1:3333", h.opsToken, 200},
	} {
		r := httptest.NewRequest(http.MethodGet, example.host+opsMetricsPath, nil)
		r.RemoteAddr = example.remote
		r.Header.Set("Authorization", "Bearer "+example.credential)
		w := httptest.NewRecorder()
		handler.ServeHTTP(w, r)
		if w.Code != example.status {
			t.Fatalf("metrics returned %d, wanted %d", w.Code, example.status)
		}
		if w.Code == 200 {
			var result struct{ Connections pathCounts }
			if json.Unmarshal(w.Body.Bytes(), &result) != nil || result.Connections != (pathCounts{Direct: 1, Relay: 1}) {
				t.Fatalf("unexpected connection counts: %s", w.Body.String())
			}
		}
	}
	reopened, err := openRouteStats(file)
	if err != nil {
		t.Fatal(err)
	}
	if counts := reopened.summary(now); counts != (pathCounts{Direct: 1, Relay: 1}) {
		t.Fatalf("unexpected persisted connection counts: %+v", counts)
	}
}

func TestStaleTURNMetricsAreUnavailable(t *testing.T) {
	now := time.Now()
	file := filepath.Join(t.TempDir(), "turn.json")
	data, err := json.Marshal(turnSnapshot{At: now.Unix(), PortsUsed: 10})
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(file, data, 0o600); err != nil {
		t.Fatal(err)
	}
	if actual := readTURNMetrics(file, now); actual == nil || actual.PortsUsed != 10 {
		t.Fatalf("unexpected TURN snapshot: %+v", actual)
	}
	if actual := readTURNMetrics(file, now.Add(31*time.Second)); actual != nil {
		t.Fatalf("stale TURN snapshot: %+v", actual)
	}
}
