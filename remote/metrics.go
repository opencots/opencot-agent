// SPDX-License-Identifier: MIT
package main

import (
	"crypto/hmac"
	"encoding/json"
	"errors"
	"log"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"
)

const day = 24 * time.Hour

type pathCounts struct {
	Direct int `json:"direct"`
	Relay  int `json:"relay"`
}

type minutePaths struct {
	Minute int64 `json:"minute"`
	pathCounts
}

type routeStats struct {
	mu      sync.Mutex
	file    string
	minutes []minutePaths
	remote  *negotiations
}

func openRouteStats(file string) (*routeStats, error) {
	s := &routeStats{file: file}
	var err error
	s.remote, err = openNegotiations(file+".negotiations", time.Now())
	if err != nil {
		log.Printf("negotiation counters unavailable: %v", err)
	}
	f, err := os.Open(file)
	if errors.Is(err, os.ErrNotExist) {
		return s, nil
	}
	if err != nil {
		return nil, err
	}
	defer f.Close()
	if err := readJSON(f, 128<<10, &s.minutes); err != nil {
		return nil, err
	}
	return s, nil
}

func (s *routeStats) record(now time.Time, path string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	minute := now.Unix() / 60
	oldest := now.Add(-day).Unix() / 60
	updated := make([]minutePaths, 0, len(s.minutes)+1)
	for _, bucket := range s.minutes {
		if bucket.Minute >= oldest && bucket.Minute <= minute {
			updated = append(updated, bucket)
		}
	}
	if len(updated) == 0 || updated[len(updated)-1].Minute != minute {
		updated = append(updated, minutePaths{Minute: minute})
	}
	last := &updated[len(updated)-1]
	if path == "direct" {
		last.Direct++
	} else {
		last.Relay++
	}
	if err := writeMetrics(s.file, updated); err != nil {
		return err
	}
	s.minutes = updated
	return nil
}

func writeMetrics(file string, value any) error {
	tmp, err := os.CreateTemp(filepath.Dir(file), ".routes-")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	err = json.NewEncoder(tmp).Encode(value)
	closeError := tmp.Close()
	if err != nil {
		return err
	}
	if closeError != nil {
		return closeError
	}
	return os.Rename(tmp.Name(), file)
}

func (s *routeStats) summary(now time.Time) pathCounts {
	s.mu.Lock()
	defer s.mu.Unlock()
	oldest, newest := now.Add(-day).Unix()/60, now.Unix()/60
	var counts pathCounts
	for _, bucket := range s.minutes {
		if bucket.Minute >= oldest && bucket.Minute <= newest {
			counts.Direct += bucket.Direct
			counts.Relay += bucket.Relay
		}
	}
	return counts
}

func (h *hub) reportPath(w http.ResponseWriter, r *http.Request) {
	g, ok := h.browser(w, r)
	if !ok {
		return
	}
	var body struct {
		Path string `json:"path"`
	}
	if readJSON(r.Body, 64, &body) != nil || (body.Path != "direct" && body.Path != "relay") {
		reject(w, 400)
		return
	}
	if h.stats == nil {
		reject(w, 503)
		return
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	p := h.peers[r.PathValue("id")]
	if p == nil || p.device != g.Device || p.answer == "" || time.Now().After(p.deadline) {
		reject(w, 404)
		return
	}
	if !p.reported {
		if err := h.stats.record(time.Now(), body.Path); err != nil {
			reject(w, 503)
			return
		}
		p.reported = true
		if body.Path == "direct" {
			h.recordNegotiation(p, negotiationCounts{Direct: 1})
		} else {
			h.recordNegotiation(p, negotiationCounts{Relay: 1})
		}
	}
	w.WriteHeader(204)
}

type turnSnapshot struct {
	At                int64   `json:"at"`
	Since             int64   `json:"since"`
	IngressBps        float64 `json:"ingressBps"`
	EgressBps         float64 `json:"egressBps"`
	IngressBytes24h   uint64  `json:"ingressBytes24h"`
	EgressBytes24h    uint64  `json:"egressBytes24h"`
	IngressPeakBps24h float64 `json:"ingressPeakBps24h"`
	EgressPeakBps24h  float64 `json:"egressPeakBps24h"`
	PortsUsed         int     `json:"portsUsed"`
	PortsPeak24h      int     `json:"portsPeak24h"`
	FirstUDP          int     `json:"firstUDP"`
	LastUDP           int     `json:"lastUDP"`
	RateAvailable     bool    `json:"rateAvailable"`
}

func readTURNMetrics(path string, now time.Time) *turnSnapshot {
	f, err := os.Open(path)
	if err != nil {
		return nil
	}
	defer f.Close()
	var turn turnSnapshot
	if readJSON(f, 8<<10, &turn) != nil || turn.At > now.Unix() || now.Unix()-turn.At > 30 {
		return nil
	}
	return &turn
}

func readOpsToken() string {
	dir := os.Getenv("CREDENTIALS_DIRECTORY")
	if dir == "" {
		return ""
	}
	data, err := os.ReadFile(filepath.Join(dir, "remote-metrics-token"))
	if err != nil {
		return ""
	}
	return strings.TrimSpace(string(data))
}

func (h *hub) opsMetrics(w http.ResponseWriter, r *http.Request) {
	remote, _, err := net.SplitHostPort(r.RemoteAddr)
	if r.Host != h.Listen || err != nil || remote != "127.0.0.1" || len(h.opsToken) < 32 {
		reject(w, 404)
		return
	}
	if !hmac.Equal([]byte(r.Header.Get("Authorization")), []byte("Bearer "+h.opsToken)) {
		reject(w, 403)
		return
	}
	now := time.Now()
	var counts *pathCounts
	var negotiations *negotiationSummary
	if h.stats != nil {
		current := h.stats.summary(now)
		counts = &current
		negotiations = h.stats.remote.summary(now, "")
	}
	writeJSON(w, 200, struct {
		Connections *pathCounts         `json:"connections"`
		TURN        *turnSnapshot       `json:"turn"`
		Remote24h   *negotiationSummary `json:"remote24h,omitempty"`
	}{counts, readTURNMetrics(h.TURNMetrics, now), negotiations})
}
