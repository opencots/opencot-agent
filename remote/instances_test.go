// SPDX-License-Identifier: MIT
package main

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestIndependentInstances(t *testing.T) {
	sessions := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if c, err := r.Cookie("__Host-oct"); err == nil {
			writeJSON(w, 200, []webSession{{AccountID: c.Value, Current: true, Expiry: time.Now().Add(time.Minute)}})
		}
	}))
	defer sessions.Close()
	h := &hub{hubConfig: hubConfig{enrollment: testEnrollment, DevOrigin: "https://dev.test", Domain: "agent.dev.test", SessionsURL: sessions.URL, UI: "ui"}, devHost: "dev.test"}
	path := filepath.Join(t.TempDir(), "agents.json")
	router, err := h.instanceRoutes(path)
	if err != nil {
		t.Fatal(err)
	}
	send := func(url string, body any, origin, owner string, expect int) {
		t.Helper()
		b, _ := json.Marshal(body)
		req := httptest.NewRequest("POST", h.DevOrigin+url, bytes.NewReader(b))
		if owner != "" {
			req.AddCookie(&http.Cookie{Name: "__Host-oct", Value: owner})
		}
		if origin != "" {
			req.Header.Set("Origin", origin)
		}
		w := httptest.NewRecorder()
		router.ServeHTTP(w, req)
		if w.Code != expect {
			t.Fatalf("route %s got %d wanted %d", url, w.Code, expect)
		}
	}
	data := enrollment{strings.Repeat("b", 25) + "a", "second-owner", strings.Repeat("2", 64)}
	approval := map[string]string{"agent": data.Agent, "challenge": offerDigest(data.Secret), "account": offerDigest(data.Agent + "\n" + data.Owner)}
	const approve = "/remote/link/approve"
	const finish = "/remote/link/finish"
	send(approve, approval, h.DevOrigin, "", 401)
	send(approve, approval, h.DevOrigin, h.Owner, 403)
	send(approve, approval, "https://wrong.test", data.Owner, 403)
	send(finish, data, "", "", 403)
	send(approve, approval, h.DevOrigin, data.Owner, 204)
	wrong := data
	wrong.Secret = h.Secret
	send(finish, wrong, "", "", 403)
	send(finish, data, "", "", 204)
	send(finish, data, "", "", 204)
	router, err = h.instanceRoutes(path)
	if err != nil {
		t.Fatal(err)
	}
	body := map[string]string{"device": strings.Repeat("a", 32)}
	shared := "https://" + h.Domain
	get := func(address string, code int) {
		t.Helper()
		w := httptest.NewRecorder()
		router.ServeHTTP(w, httptest.NewRequest("GET", address, nil))
		if w.Code != code {
			t.Fatalf("%s returned %d, want %d", address, w.Code, code)
		}
	}
	get(shared+"/remote/connect.js", 200)
	for _, invalid := range []string{"/", "/remote/link", "/remote/" + h.Agent, "/" + strings.Repeat("c", 25) + "a", "/" + data.Agent + "/extra", "/invalid"} {
		get(shared+invalid, 404)
	}
	for _, pair := range []struct{ e, b enrollment }{{testEnrollment, data}, {data, testEnrollment}} {
		e, b := pair.e, pair.b
		url := "/remote/client/" + e.Agent + "/auth"
		get(shared+"/"+e.Agent, 200)
		get(shared+"/"+e.Agent+"/", 200)
		get("https://"+e.Agent+"."+h.Domain+"/", 404)
		get(h.DevOrigin+"/remote/"+e.Agent, 404)
		get("https://"+e.Agent+"."+h.Domain+"/"+b.Agent, 404)
		send(url, body, shared, e.Owner, 200)
		send(url, body, shared, b.Owner, 401)
		send(url, body, shared+".example", e.Owner, 403)
		pre := httptest.NewRequest("OPTIONS", h.DevOrigin+url, nil)
		pre.Header.Set("Origin", shared)
		cors := httptest.NewRecorder()
		router.ServeHTTP(cors, pre)
		if cors.Code != 204 || cors.Header().Get("Access-Control-Allow-Origin") != shared {
			t.Fatal("portal did not allow the path UI")
		}
		token := h.token(grant{Kind: "browser", Agent: h.Agent, Owner: h.Owner, Device: strings.Repeat("a", 16), Until: time.Now().Add(time.Minute).Unix()})
		answer := httptest.NewRequest("GET", shared+"/remote/client/"+e.Agent+"/answer/"+strings.Repeat("a", 32), nil)
		answer.Header.Set("Authorization", "Bearer "+token)
		record := httptest.NewRecorder()
		router.ServeHTTP(record, answer)
		if (e.Agent == h.Agent && record.Code != 404) || (e.Agent != h.Agent && record.Code != 403) {
			t.Fatalf("unexpected browser grant status %d", record.Code)
		}
		send(url, body, "https://"+e.Agent+"."+h.Domain, e.Owner, 403)
		send(url, body, h.DevOrigin, b.Owner, 401)
		send(url, body, "https://"+b.Agent+"."+h.Domain, e.Owner, 403)
		req := httptest.NewRequest("GET", h.DevOrigin+"/remote/agent/"+e.Agent+"/offer", nil)
		req.Header.Set("Authorization", "Bearer "+b.Secret)
		w := httptest.NewRecorder()
		router.ServeHTTP(w, req)
		if w.Code != 403 {
			t.Fatal("cross-instance access")
		}
	}
	reg := router.(*instanceRegistry)
	if len(reg.handlers) != 2 {
		t.Fatal("legacy instance lost")
	}
}
