// SPDX-License-Identifier: MIT
package main

import (
	"bytes"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestUsageVerification(t *testing.T) {
	h, dir := directoryHub(t)
	const token = "test-service-token-for-usage-verification"
	secondary := enrollment{strings.Repeat("b", 25) + "a", directoryBob, strings.Repeat("b", 64)}
	path := filepath.Join(dir, "registry.json")
	data, _ := json.Marshal(map[string]enrollment{secondary.Agent: secondary})
	if err := os.WriteFile(path, data, 0600); err != nil {
		t.Fatal(err)
	}
	open := func(key, file string) http.Handler {
		t.Helper()
		if err := os.WriteFile(filepath.Join(dir, "usage-verifier-token"), []byte(key+"\n"), 0600); err != nil {
			t.Fatal(err)
		}
		handler, err := h.instanceRoutes(file)
		if err != nil {
			t.Fatal(err)
		}
		return handler
	}
	expected := usageProof{RemoteUID: h.Agent, CallID: directoryAlice, Model: "gpt-6-luna", TokenHash: strings.Repeat("f", 64),
		// Independent Node.js fixture using the ASCII enrollment key.
		Proof: "a0dee1d8974ff6a786aebc45b8950e36eff0869eebb83ab7813ae932ef1673a9"}
	verify := func(handler http.Handler, account, key string, u usageProof, status int, change ...func(*http.Request)) {
		t.Helper()
		data, _ := json.Marshal(u)
		r := httptest.NewRequest("POST", "http://"+h.Listen+usageVerificationPath, bytes.NewReader(data))
		r.RemoteAddr = "127.0.0.1:5555"
		r.Header.Set("X-Oct-Account-ID", account)
		r.Header.Set("Authorization", "Bearer "+key)
		for _, f := range change {
			f(r)
		}
		w := httptest.NewRecorder()
		handler.ServeHTTP(w, r)
		if w.Code != status || w.Header().Get("Cache-Control") != "no-store" || status == 204 && w.Body.Len() != 0 || strings.Contains(w.Body.String(), h.Secret) || strings.Contains(w.Body.String(), expected.Proof) {
			t.Fatalf("verification status=%d wanted %d", w.Code, status)
		}
	}
	for _, key := range []string{"", "short", h.opsToken, directoryKey} {
		verify(open(key, path), directoryAlice, key, expected, 404)
	}
	verify(open(token, ""), directoryAlice, token, expected, 204)
	handler := open(token, path)
	verify(handler, directoryAlice, token, expected, 204)
	verify(handler, directoryBob, token, expected, 403)
	verify(handler, directoryAlice, directoryKey, expected, 403)
	verify(handler, directoryAlice, token, expected, 404, func(r *http.Request) { r.Host = h.devHost })
	verify(handler, directoryAlice, token, expected, 404, func(r *http.Request) { r.RemoteAddr = "192.0.2.1:9999" })
	verify(handler, directoryAlice, token, expected, 404, func(r *http.Request) { r.Header.Set("Origin", h.DevOrigin) })
	verify(handler, directoryAlice, token, expected, 400, func(r *http.Request) { r.Header.Add("X-Oct-Account-ID", directoryBob) })
	for _, test := range []struct {
		code int
		edit func(*usageProof)
	}{
		{403, func(u *usageProof) { u.CallID = directoryBob }},
		{403, func(u *usageProof) { u.TokenHash = strings.Repeat("a", 64) }},
		{403, func(u *usageProof) { u.Model = "gpt-other" }},
		{403, func(u *usageProof) { u.Proof = strings.Repeat("b", 64) }},
		{403, func(u *usageProof) { u.RemoteUID = secondary.Agent }},
		{400, func(u *usageProof) { u.CallID = "01234567-0123-1123-8123-012345678901" }},
		{400, func(u *usageProof) { u.Model = "gpt\nother" }},
		{400, func(u *usageProof) { u.Model = strings.Repeat("a", 129) }},
		{400, func(u *usageProof) { u.Proof = strings.ToUpper(u.Proof) }},
	} {
		u := expected
		test.edit(&u)
		verify(handler, directoryAlice, token, u, test.code)
	}
	u := expected
	u.RemoteUID = secondary.Agent
	mac := hmac.New(sha256.New, []byte(secondary.Secret))
	mac.Write([]byte("opencot-usage-v1\n" + directoryBob + "\n" + secondary.Agent + "\n" + u.CallID + "\n" + u.TokenHash + "\n" + u.Model))
	u.Proof = hex.EncodeToString(mac.Sum(nil))
	verify(handler, directoryBob, token, u, 204)
	verify(handler, directoryAlice, token, u, 403)
}
