// SPDX-License-Identifier: MIT
package main

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"net/http"
	"regexp"
	"strings"
	"unicode"
)

const usageVerificationPath = "/internal/owner/verify-usage"

var usageCallID = regexp.MustCompile("^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$")

type usageProof struct {
	RemoteUID string `json:"remoteUid"`
	CallID    string `json:"callId"`
	Proof     string `json:"proof"`
	TokenHash string `json:"tokenHash"`
	Model     string `json:"model"`
}

// The model gateway supplies the authenticated account and digest of its
// actual bearer. It owns call deduplication. No model inputs, bearer tokens
// or registration keys cross this boundary.
func (reg *instanceRegistry) verifyUsage(w http.ResponseWriter, r *http.Request) {
	account := reg.ownerService(w, r, http.MethodPost, usageVerificationPath, reg.usageToken)
	if account == "" {
		return
	}
	var u usageProof
	if readJSON(r.Body, 4096, &u) != nil || !agentIDPattern.MatchString(u.RemoteUID) ||
		!usageCallID.MatchString(u.CallID) || !digestPattern.MatchString(u.Proof) ||
		!digestPattern.MatchString(u.TokenHash) || u.Model == "" || len(u.Model) > 128 ||
		strings.TrimSpace(u.Model) != u.Model || strings.IndexFunc(u.Model, unicode.IsControl) >= 0 {
		reject(w, http.StatusBadRequest)
		return
	}
	enrollment := reg.primary.enrollment
	if u.RemoteUID != enrollment.Agent {
		reg.mu.RLock()
		enrollment = reg.entries[u.RemoteUID]
		reg.mu.RUnlock()
	}
	if enrollment.Owner != account || enrollment.Agent != u.RemoteUID {
		reject(w, http.StatusForbidden)
		return
	}
	mac := hmac.New(sha256.New, []byte(enrollment.Secret))
	mac.Write([]byte(strings.Join([]string{"opencot-usage-v1", account, u.RemoteUID, u.CallID, u.TokenHash, u.Model}, "\n")))
	signature, _ := hex.DecodeString(u.Proof) // digestPattern has already checked the exact encoding.
	if !hmac.Equal(signature, mac.Sum(nil)) {
		reject(w, http.StatusForbidden)
		return
	}
	w.WriteHeader(http.StatusNoContent)
}
