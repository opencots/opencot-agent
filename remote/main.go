// SPDX-License-Identifier: MIT
package main

import (
	"bufio"
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base32"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"os"
	"os/signal"
	"regexp"
	"strings"
	"syscall"
	"time"
)

var agentIDPattern = regexp.MustCompile(`^[a-z2-7]{25}[aeimquy4]$`)
var devicePattern = regexp.MustCompile(`^[a-f0-9]{16}$`)
var requestPattern = regexp.MustCompile(`^[a-f0-9]{32}$`)

type enrollment struct {
	Agent  string `json:"agent"`
	Owner  string `json:"owner"`
	Secret string `json:"secret"`
}

func (e enrollment) valid() bool {
	key, err := hex.DecodeString(e.Secret)
	return agentIDPattern.MatchString(e.Agent) && e.Owner != "" && len(e.Owner) <= 128 && err == nil && len(key) == 32
}

type grant struct {
	Kind      string `json:"kind"`
	Agent     string `json:"agent"`
	Owner     string `json:"owner,omitempty"`
	Subject   string `json:"subject,omitempty"`
	ServiceID string `json:"serviceId,omitempty"`
	Name      string `json:"name,omitempty"`
	UID       string `json:"uid,omitempty"`
	Device    string `json:"device"`
	ID        string `json:"id,omitempty"`
	Offer     string `json:"offer,omitempty"`
	Until     int64  `json:"until"`
}

func (e enrollment) token(g grant) string {
	body, _ := json.Marshal(g)
	encoded := base64.RawURLEncoding.EncodeToString(body)
	sig := hmac.New(sha256.New, []byte(e.Secret))
	sig.Write([]byte(encoded))
	return encoded + "." + hex.EncodeToString(sig.Sum(nil))
}

func (e enrollment) verify(token, kind string) (grant, error) {
	var g grant
	payload, tag, found := strings.Cut(token, ".")
	sig := hmac.New(sha256.New, []byte(e.Secret))
	sig.Write([]byte(payload))
	if !found || len(payload) > 1024 || !hmac.Equal([]byte(hex.EncodeToString(sig.Sum(nil))), []byte(tag)) {
		return g, errors.New("invalid remote grant")
	}
	body, err := base64.RawURLEncoding.DecodeString(payload)
	if err != nil || json.Unmarshal(body, &g) != nil || g.Kind != kind || g.Agent != e.Agent || !e.validAudience(g) ||
		!devicePattern.MatchString(g.Device) || g.Until <= time.Now().Unix() {
		return grant{}, errors.New("expired or mismatched remote grant")
	}
	return g, nil
}

func randomHex(size int) string {
	value := make([]byte, size)
	rand.Read(value)
	return hex.EncodeToString(value)
}

func offerDigest(sdp string) string {
	sum := sha256.Sum256([]byte(sdp))
	return hex.EncodeToString(sum[:])
}

func readJSON(r io.Reader, max int64, out any) error {
	data, err := io.ReadAll(io.LimitReader(r, max+1))
	if err != nil || int64(len(data)) > max {
		return errors.New("request too large")
	}
	d := json.NewDecoder(strings.NewReader(string(data)))
	d.DisallowUnknownFields()
	if err = d.Decode(out); err != nil {
		return err
	}
	if d.Decode(new(any)) != io.EOF {
		return errors.New("unexpected trailing JSON")
	}
	return nil
}

func writeJSON(w http.ResponseWriter, status int, value any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(value)
}

func reject(w http.ResponseWriter, status int) {
	writeJSON(w, status, map[string]string{"error": http.StatusText(status)})
}

func bearer(r *http.Request) string {
	return strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer ")
}

var httpClient = &http.Client{Timeout: 18 * time.Second, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}

func main() {
	if len(os.Args) == 2 && os.Args[1] == "id" {
		value := make([]byte, 16)
		rand.Read(value)
		fmt.Println(strings.ToLower(base32.StdEncoding.WithPadding(base32.NoPadding).EncodeToString(value)))
		return
	}
	if len(os.Args) == 3 && os.Args[1] == "hub" {
		file, err := os.Open(os.Args[2])
		if err != nil {
			log.Fatal(err)
		}
		defer file.Close()
		var c hubConfig
		if err := readJSON(file, 32<<10, &c); err != nil {
			log.Fatal("invalid hub config")
		}
		log.Fatal(runHub(c))
	}
	if len(os.Args) == 3 && os.Args[1] == "turn" {
		file, err := os.Open(os.Args[2])
		if err != nil {
			log.Fatal(err)
		}
		defer file.Close()
		var c turnConfig
		if err := readJSON(file, 16<<10, &c); err != nil {
			log.Fatal("invalid TURN config")
		}
		log.Fatal(runTURN(c))
	}
	if len(os.Args) == 2 && (os.Args[1] == "agent" || os.Args[1] == "agent-managed") {
		ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
		defer cancel()
		var c agentConfig
		var report func(agentStatus)
		if os.Args[1] == "agent-managed" {
			pipe := bufio.NewReaderSize(os.Stdin, 32<<10)
			line, err := pipe.ReadSlice('\n')
			if err != nil || readJSON(bytes.NewReader(line), 32<<10, &c) != nil {
				log.Fatal("invalid agent config")
			}
			disconnect := make(chan string, 16)
			c.disconnect = disconnect
			go func() {
				defer cancel()
				for {
					line, err := pipe.ReadSlice('\n')
					var cmd struct {
						Disconnect string `json:"disconnect"`
					}
					if err != nil || readJSON(bytes.NewReader(line), 1024, &cmd) != nil || !requestPattern.MatchString(cmd.Disconnect) {
						return
					}
					select {
					case disconnect <- cmd.Disconnect:
					case <-ctx.Done():
						return
					}
				}
			}()
			out := json.NewEncoder(os.Stdout)
			report = func(s agentStatus) {
				if out.Encode(s) != nil {
					cancel()
				}
			}
		} else if readJSON(os.Stdin, 32<<10, &c) != nil {
			log.Fatal("invalid agent config")
		}
		if err := runAgent(ctx, c, report); err != nil {
			log.Fatal(err)
		}
		return
	}
	log.Fatal("usage: opencot-remote id | hub CONFIG | turn CONFIG | agent | agent-managed")
}
