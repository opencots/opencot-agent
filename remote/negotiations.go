// SPDX-License-Identifier: MIT
package main

import (
	"errors"
	"log"
	"maps"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"
)

// All observations for an exchange belong to the minute when its offer
// was accepted. A direct attempt and a later TURN attempt are distinct.
// Absence of a path report is not evidence of a failed connection.
type negotiationCounts struct {
	Attempts       int64 `json:"attempts"`
	RelayAttempts  int64 `json:"relayAttempts"`
	Answers        int64 `json:"answers"`
	AnswerTimeouts int64 `json:"answerTimeouts"`
	Superseded     int64 `json:"superseded"`
	Direct         int64 `json:"direct"`
	Relay          int64 `json:"relay"`
	AnswerMsTotal  int64 `json:"answerMsTotal"`
}

func (n *negotiationCounts) add(d negotiationCounts) {
	n.Attempts += d.Attempts
	n.RelayAttempts += d.RelayAttempts
	n.Answers += d.Answers
	n.AnswerTimeouts += d.AnswerTimeouts
	n.Superseded += d.Superseded
	n.Direct += d.Direct
	n.Relay += d.Relay
	n.AnswerMsTotal += d.AnswerMsTotal
}

type negotiationSummary struct {
	Since int64 `json:"since"`
	negotiationCounts
}

type negotiationMinute struct {
	agents         map[string]negotiationCounts
	total          negotiationCounts
	dirty, writing bool
}

// Keep the legacy aggregate file untouched. A snapshot only contains
// counters and a scoped digest, never SDP, device, credentials or account.
type negotiations struct {
	mu      sync.Mutex
	dir     string
	since   int64
	buckets map[int64]*negotiationMinute
	oldest  int64
	writers sync.WaitGroup
}

func (h *hub) negotiationKey() string { return offerDigest(h.Owner + "\n" + h.Agent) }

func (h *hub) recordNegotiation(p *exchange, d negotiationCounts) {
	if h.stats != nil && h.stats.remote != nil && !p.started.IsZero() {
		h.stats.remote.record(p.started, h.negotiationKey(), d)
	}
}

func (s *negotiations) file(minute int64) string {
	return filepath.Join(s.dir, strconv.FormatInt(minute, 10)+".json")
}

func openNegotiations(dir string, now time.Time) (*negotiations, error) {
	if err := os.MkdirAll(dir, 0700); err != nil {
		return nil, err
	}
	s := &negotiations{dir: dir, buckets: map[int64]*negotiationMinute{}, oldest: now.Add(-day).Unix() / 60}
	file := filepath.Join(dir, "since")
	raw, err := os.ReadFile(file)
	if errors.Is(err, os.ErrNotExist) {
		s.since = now.Unix()
		if err := writeMetrics(file, s.since); err != nil {
			return nil, err
		}
	} else if err != nil {
		return nil, err
	} else {
		s.since, err = strconv.ParseInt(strings.TrimSpace(string(raw)), 10, 64)
		if err != nil || s.since <= 0 {
			return nil, errors.New("invalid monitoring start")
		}
	}
	files, err := os.ReadDir(dir)
	if err != nil {
		return nil, err
	}
	for _, entry := range files {
		minute, err := strconv.ParseInt(strings.TrimSuffix(entry.Name(), ".json"), 10, 64)
		if err != nil || !entry.Type().IsRegular() || entry.Name() != filepath.Base(s.file(minute)) {
			continue
		}
		if minute < s.oldest {
			_ = os.Remove(s.file(minute))
			continue
		}
		if minute > now.Unix()/60 {
			continue
		}
		f, err := os.Open(s.file(minute))
		if err != nil {
			return nil, err
		}
		b := &negotiationMinute{}
		err = readJSON(f, 4<<20, &b.agents)
		f.Close()
		if err != nil || b.agents == nil {
			return nil, errors.New("invalid connection counters")
		}
		for key, d := range b.agents {
			if !digestPattern.MatchString(key) {
				return nil, errors.New("invalid connection scope")
			}
			b.total.add(d)
		}
		s.buckets[minute] = b
	}
	return s, nil
}

func (s *negotiations) record(start time.Time, key string, d negotiationCounts) {
	minute := start.Unix() / 60
	s.mu.Lock()
	defer s.mu.Unlock()
	if minute < s.oldest {
		return
	}
	if oldest := start.Add(-day).Unix() / 60; oldest > s.oldest {
		for m := range s.buckets {
			if m < oldest {
				delete(s.buckets, m)
				_ = os.Remove(s.file(m))
			}
		}
		s.oldest = oldest
	}
	b := s.buckets[minute]
	if b == nil {
		b = &negotiationMinute{agents: map[string]negotiationCounts{}}
		s.buckets[minute] = b
	}
	n := b.agents[key]
	n.add(d)
	b.agents[key] = n
	b.total.add(d)
	b.dirty = true
	if !b.writing {
		b.writing = true
		s.writers.Add(1)
		go s.persist(minute, b)
	}
}

// Coalesce concurrent changes to the current minute. Disk latency must
// not hold the offer/answer lock or cause a live connection to fail.
func (s *negotiations) persist(minute int64, b *negotiationMinute) {
	defer s.writers.Done()
	s.mu.Lock()
	defer s.mu.Unlock()
	for b.dirty {
		snapshot := maps.Clone(b.agents)
		b.dirty = false
		s.mu.Unlock()
		if err := writeMetrics(s.file(minute), snapshot); err != nil {
			log.Printf("persist negotiation counters: %v", err)
		}
		s.mu.Lock()
	}
	b.writing = false
}

func (s *negotiations) summary(now time.Time, key string) *negotiationSummary {
	if s == nil {
		return nil
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	oldest, newest := now.Add(-day).Unix()/60, now.Unix()/60
	result := &negotiationSummary{Since: max(s.since, oldest*60)}
	for m, b := range s.buckets {
		if m < oldest || m > newest {
			continue
		}
		if key == "" {
			result.add(b.total)
		} else {
			result.add(b.agents[key])
		}
	}
	return result
}
