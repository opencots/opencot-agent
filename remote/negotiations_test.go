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
	"sync"
	"testing"
	"testing/synctest"
	"time"
)

func TestNegotiationOwnerAndGlobalMetrics(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		h, dir := directoryHub(t)
		var err error
		h.notify = make(chan struct{})
		h.peers = make(map[string]*exchange)
		statsFile := filepath.Join(dir, "routes.json")
		h.stats, err = openRouteStats(statsFile)
		if err != nil || h.stats.remote == nil {
			t.Fatal("cannot start counters", err)
		}
		// A legacy record can only be attributed to the aggregate.
		if err = h.stats.record(time.Now(), "direct"); err != nil {
			t.Fatal(err)
		}
		bob := enrollment{strings.Repeat("a", 26), directoryBob, strings.Repeat("b", 64)}
		ownSecond := enrollment{strings.Repeat("c", 25) + "a", directoryAlice, strings.Repeat("c", 64)}
		entries := map[string]enrollment{bob.Agent: bob, ownSecond.Agent: ownSecond}
		raw, _ := json.Marshal(entries)
		registryFile := filepath.Join(dir, "registry.json")
		if err = os.WriteFile(registryFile, raw, 0600); err != nil {
			t.Fatal(err)
		}
		reg, err := h.instanceRoutes(registryFile)
		if err != nil {
			t.Fatal(err)
		}
		run := func(r *http.Request, code int) []byte {
			t.Helper()
			w := httptest.NewRecorder()
			reg.ServeHTTP(w, r)
			if w.Code != code {
				t.Fatalf("%s %s: got %d want %d", r.Method, r.URL.Path, w.Code, code)
			}
			return w.Body.Bytes()
		}
		post := func(e enrollment, path string, data any, code int) []byte {
			t.Helper()
			b, _ := json.Marshal(data)
			origin := "https://" + h.Domain
			r := httptest.NewRequest("POST", origin+"/remote/client/"+e.Agent+path, bytes.NewReader(b))
			g := grant{Kind: "browser", Agent: e.Agent, Owner: e.Owner, Device: "abcd1234abcd1234", Until: time.Now().Add(time.Minute).Unix()}
			r.Header.Set("Origin", origin)
			r.Header.Set("Authorization", "Bearer "+e.token(g))
			return run(r, code)
		}
		offerFor := func(e enrollment, relay bool) string {
			t.Helper()
			raw := post(e, "/offer", map[string]any{"sdp": "v=0\r\n", "relayOnly": relay}, 202)
			var result struct{ ID string }
			if json.Unmarshal(raw, &result) != nil || result.ID == "" {
				t.Fatal("missing offer")
			}
			return result.ID
		}
		answer := func(e enrollment, id string) {
			t.Helper()
			base := h.DevOrigin + "/remote/agent/" + e.Agent
			r := httptest.NewRequest("GET", base+"/offer", nil)
			r.Header.Set("Authorization", "Bearer "+e.Secret)
			run(r, 200)
			time.Sleep(150 * time.Millisecond)
			for _, code := range []int{204, 404} {
				r := httptest.NewRequest("POST", base+"/answer/"+id, strings.NewReader(`{"sdp":"v=0\r\n"}`))
				r.Header.Set("Authorization", "Bearer "+e.Secret)
				run(r, code)
			}
		}
		offerFor(h.enrollment, false) // Replaced before an answer.
		id := offerFor(h.enrollment, true)
		answer(h.enrollment, id)
		for _, path := range []string{"relay", "direct"} {
			post(h.enrollment, "/path/"+id, map[string]string{"path": path}, 204)
		}
		id = offerFor(ownSecond, false)
		answer(ownSecond, id)
		post(ownSecond, "/path/"+id, map[string]string{"path": "direct"}, 204)
		offerFor(bob, false) // No Agent present to poll, no further traffic.
		id = offerFor(ownSecond, false)
		answer(ownSecond, id) // No path report should not count as timeout.
		time.Sleep(41 * time.Second)
		synctest.Wait()
		dirFor := func(owner string) []directoryAgent {
			t.Helper()
			var result struct{ Agents []directoryAgent }
			if json.Unmarshal(run(directoryGET(h, owner), 200), &result) != nil {
				t.Fatal("bad directory")
			}
			return result.Agents
		}
		a, b := dirFor(directoryAlice), dirFor(directoryBob)
		if len(a) != 2 || len(b) != 1 || len(dirFor(directoryEmpty)) != 0 {
			t.Fatal("incorrect account filter")
		}
		check := func(row directoryAgent, e enrollment, expected negotiationCounts) {
			t.Helper()
			if row.RemoteUID != e.Agent || row.Remote24h == nil || row.Remote24h.negotiationCounts != expected {
				t.Fatalf("unexpected scoped counts: %+v expected %+v", row.Remote24h, expected)
			}
		}
		check(a[0], h.enrollment, negotiationCounts{Attempts: 2, RelayAttempts: 1, Answers: 1, Superseded: 1, Relay: 1, AnswerMsTotal: 150})
		check(a[1], ownSecond, negotiationCounts{Attempts: 2, Answers: 2, Direct: 1, AnswerMsTotal: 300})
		check(b[0], bob, negotiationCounts{Attempts: 1, AnswerTimeouts: 1})

		r := httptest.NewRequest("GET", "http://"+h.Listen+opsMetricsPath, nil)
		r.RemoteAddr = "127.0.0.1:4556"
		r.Header.Set("Authorization", "Bearer "+h.opsToken)
		var agg struct {
			Connections pathCounts
			Remote24h   negotiationSummary
		}
		data := run(r, 200)
		if json.Unmarshal(data, &agg) != nil || agg.Connections != (pathCounts{Direct: 2, Relay: 1}) || strings.Contains(string(data), bob.Agent) {
			t.Fatal("unexpected aggregate")
		}
		expected := negotiationCounts{Attempts: 5, RelayAttempts: 1, Answers: 3, AnswerTimeouts: 1, Superseded: 1, Direct: 1, Relay: 1, AnswerMsTotal: 450}
		if agg.Remote24h.negotiationCounts != expected {
			t.Fatalf("bad aggregate counters: %+v", agg)
		}
		h.stats.remote.writers.Wait()
		restored, err := openRouteStats(statsFile)
		if err != nil || restored.remote == nil {
			t.Fatal("load persisted counters", err)
		}
		if restored.summary(time.Now()) != agg.Connections || *restored.remote.summary(time.Now(), "") != agg.Remote24h {
			t.Fatal("restart lost metrics")
		}
		if *restored.remote.summary(time.Now(), h.negotiationKey()) != *a[0].Remote24h {
			t.Fatal("restart lost scoped counts")
		}
		h.Owner = directoryBob
		if restored.remote.summary(time.Now(), h.negotiationKey()).Attempts != 0 {
			t.Fatal("new owner inherited prior owner counters")
		}
		if restored.remote.summary(time.Now().Add(25*time.Hour), "").Attempts != 0 {
			t.Fatal("expired record counted")
		}
	})
}

func TestConcurrentNegotiationSnapshots(t *testing.T) {
	now := time.Now()
	dir := t.TempDir()
	s, err := openNegotiations(dir, now)
	if err != nil {
		t.Fatal(err)
	}
	var group sync.WaitGroup
	for i := 0; i < 60; i++ {
		group.Go(func() {
			s.record(now, offerDigest("scope"), negotiationCounts{Attempts: 1})
			_ = s.summary(now, "")
		})
	}
	group.Wait()
	s.writers.Wait()
	restored, err := openNegotiations(dir, now)
	if err != nil || restored.summary(now, "").Attempts != 60 {
		t.Fatal("concurrent save lost events")
	}
	expired, err := openNegotiations(dir, now.Add(25*time.Hour))
	if err != nil || expired.summary(now.Add(25*time.Hour), "").Attempts != 0 {
		t.Fatal("expired observations survived")
	}
}
