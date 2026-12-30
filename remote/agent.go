// SPDX-License-Identifier: MIT
package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"log"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/pion/webrtc/v4"
)

type agentConfig struct {
	enrollment
	Signal      string `json:"signal"`
	Bridge      string `json:"bridge"`
	BridgeToken string `json:"bridgeToken"`
	disconnect  <-chan string
}

type peerRequest struct {
	ID   string          `json:"id"`
	Body json.RawMessage `json:"body"`
}

type peerFrame struct {
	ID     string `json:"id"`
	Status int    `json:"status"`
	Chunk  []byte `json:"chunk"`
	Last   bool   `json:"last"`
}

type agentStatus struct {
	Online bool `json:"online"`
	Direct int  `json:"direct"`
	Relay  int  `json:"relay"`
}

type agentPeer struct {
	*webrtc.PeerConnection
	channel  atomic.Pointer[webrtc.DataChannel]
	exchange string
}

func peerPath(pc *agentPeer) string {
	ch := pc.channel.Load()
	if ch == nil || ch.ReadyState() != webrtc.DataChannelStateOpen || pc.ConnectionState() != webrtc.PeerConnectionStateConnected {
		return ""
	}
	pair, err := pc.SCTP().Transport().ICETransport().GetSelectedCandidatePair()
	if err != nil || pair == nil || pair.Local == nil || pair.Remote == nil {
		return ""
	}
	if pair.Local.Typ == webrtc.ICECandidateTypeRelay || pair.Remote.Typ == webrtc.ICECandidateTypeRelay {
		return "relay"
	}
	return "direct"
}

func runAgent(ctx context.Context, c agentConfig, report func(agentStatus)) error {
	signal, signalErr := url.Parse(c.Signal)
	bridge, bridgeErr := url.Parse(c.Bridge)
	if !c.valid() || signalErr != nil || signal.Scheme != "https" || signal.User != nil || signal.RawQuery != "" || signal.Fragment != "" ||
		bridgeErr != nil || bridge.Scheme != "http" || bridge.Hostname() != "127.0.0.1" || bridge.Path != "/call" || len(c.BridgeToken) != 64 {
		return errors.New("invalid remote agent configuration")
	}
	var mu sync.Mutex
	var online atomic.Bool
	active := make(map[string]*agentPeer)
	if c.disconnect != nil {
		go func() {
			for {
				select {
				case <-ctx.Done():
					return
				case id := <-c.disconnect:
					mu.Lock()
					for device, pc := range active {
						if pc.exchange == id {
							delete(active, device)
							_ = pc.Close()
						}
					}
					mu.Unlock()
				}
			}
		}()
	}
	defer func() {
		mu.Lock()
		defer mu.Unlock()
		for _, pc := range active {
			_ = pc.Close()
		}
	}()
	if report != nil {
		go func() {
			tick := time.NewTicker(2 * time.Second)
			defer tick.Stop()
			for {
				select {
				case <-ctx.Done():
					return
				case <-tick.C:
					status := agentStatus{Online: online.Load()}
					mu.Lock()
					for _, pc := range active {
						switch peerPath(pc) {
						case "direct":
							status.Direct++
						case "relay":
							status.Relay++
						}
					}
					mu.Unlock()
					report(status)
				}
			}
		}()
	}
	slots := make(chan struct{}, 8)
	checks := make(chan struct{}, 8)
	for ctx.Err() == nil {
		var next offer
		status, err := c.signal(ctx, http.MethodGet, "/offer", nil, &next)
		online.Store(err == nil)
		if err != nil {
			if ctx.Err() != nil {
				break
			}
			log.Print("remote signaling unavailable")
			select {
			case <-ctx.Done():
			case <-time.After(3 * time.Second):
			}
			continue
		}
		if status == http.StatusNoContent {
			continue
		}
		if next.Check {
			select {
			case checks <- struct{}{}:
				go func() {
					defer func() { <-checks }()
					c.checkGuest(ctx, next)
				}()
			default:
			}
			continue
		}
		g, err := c.verify(next.Grant, "peer")
		if err != nil {
			g, err = c.verify(next.Grant, "guest-peer")
		}
		if err != nil || g.ID != next.ID || g.Offer != offerDigest(next.SDP) || !cleanSDP(next.SDP) || !requestPattern.MatchString(next.ID) {
			continue
		}
		select {
		case slots <- struct{}{}:
		default:
			continue
		}
		go func() {
			defer func() { <-slots }()
			pc, err := c.answer(ctx, next)
			if err != nil {
				log.Print("remote peer could not connect")
				return
			}
			mu.Lock()
			if ctx.Err() != nil {
				mu.Unlock()
				_ = pc.Close()
				return
			}
			old := active[g.Device]
			active[g.Device] = pc
			mu.Unlock()
			if old != nil {
				_ = old.Close()
			}
			time.AfterFunc(time.Until(time.Unix(g.Until, 0)), func() {
				_ = pc.Close()
				mu.Lock()
				if active[g.Device] == pc {
					delete(active, g.Device)
				}
				mu.Unlock()
			})
		}()
	}
	return nil
}

func (c agentConfig) signal(ctx context.Context, method, path string, body any, result any) (int, error) {
	var data []byte
	if body != nil {
		data, _ = json.Marshal(body)
	}
	r, err := http.NewRequestWithContext(ctx, method, strings.TrimSuffix(c.Signal, "/")+"/remote/agent/"+c.Agent+path, bytes.NewReader(data))
	if err != nil {
		return 0, err
	}
	r.Header.Set("Authorization", "Bearer "+c.Secret)
	r.Header.Set("Content-Type", "application/json")
	if path == "/offer" {
		r.Header.Set(guestHeader, "1")
	}
	resp, err := httpClient.Do(r)
	if err != nil {
		return 0, err
	}
	defer resp.Body.Close()
	if resp.StatusCode == http.StatusNoContent {
		return resp.StatusCode, nil
	}
	if resp.StatusCode != http.StatusOK || result == nil {
		return resp.StatusCode, errors.New("signaling rejected")
	}
	return resp.StatusCode, readJSON(resp.Body, 64<<10, result)
}

func (c agentConfig) answer(ctx context.Context, next offer) (*agentPeer, error) {
	config := webrtc.Configuration{}
	for _, ice := range next.ICE {
		config.ICEServers = append(config.ICEServers, webrtc.ICEServer{URLs: ice.URLs, Username: ice.Username, Credential: ice.Credential})
	}
	if next.RelayOnly {
		config.ICETransportPolicy = webrtc.ICETransportPolicyRelay
	}
	pc, err := webrtc.NewPeerConnection(config)
	if err != nil {
		return nil, err
	}
	peer := &agentPeer{PeerConnection: pc, exchange: next.ID}
	connected := false
	defer func() {
		if !connected {
			_ = pc.Close()
		}
	}()
	var channelOnce sync.Once
	pc.OnDataChannel(func(ch *webrtc.DataChannel) {
		if ch.Label() != "opencot" {
			_ = ch.Close()
			return
		}
		handled := false
		channelOnce.Do(func() {
			handled = true
			peer.channel.Store(ch)
			c.bindChannel(ch, next.Grant)
		})
		if !handled {
			_ = ch.Close()
		}
	})
	pc.OnConnectionStateChange(func(state webrtc.PeerConnectionState) {
		if state == webrtc.PeerConnectionStateFailed {
			_ = pc.Close()
		}
	})
	if err := pc.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeOffer, SDP: next.SDP}); err != nil {
		return nil, err
	}
	answer, err := pc.CreateAnswer(nil)
	if err != nil {
		return nil, err
	}
	complete := webrtc.GatheringCompletePromise(pc)
	if err := pc.SetLocalDescription(answer); err != nil {
		return nil, err
	}
	select {
	case <-ctx.Done():
		return nil, ctx.Err()
	case <-complete:
	case <-time.After(8 * time.Second):
	}
	if _, err := c.signal(ctx, http.MethodPost, "/answer/"+next.ID, map[string]string{"sdp": pc.LocalDescription().SDP}, nil); err != nil {
		return nil, err
	}
	connected = true
	return peer, nil
}

func (c agentConfig) bindChannel(ch *webrtc.DataChannel, token string) {
	send := &framePump{ch: ch}
	admission := newPeerAdmission()
	ch.OnMessage(func(message webrtc.DataChannelMessage) {
		var request peerRequest
		if len(message.Data) > 64<<10 || json.Unmarshal(message.Data, &request) != nil || !requestPattern.MatchString(request.ID) {
			return
		}
		var body struct {
			Action string `json:"action"`
		}
		_ = json.Unmarshal(request.Body, &body)
		release, busy := admission.reserve(body.Action)
		if release == nil {
			// A stalled client cannot create an unbounded queue of errors.
			_ = ch.Close()
			return
		}
		if busy != "" {
			send.submit(request.ID, 429, []byte(busy), release)
			return
		}
		go func() {
			status, payload := c.callBridge(token, request.Body)
			send.submit(request.ID, status, payload, release)
		}()
	})
}

func (c agentConfig) callBridge(token string, payload []byte) (int, []byte) {
	ctx, cancel := context.WithTimeout(context.Background(), 14*time.Second)
	defer cancel()
	return c.bridgeRequest(ctx, token, payload)
}

func (c agentConfig) bridgeRequest(ctx context.Context, token string, payload []byte) (int, []byte) {
	r, err := http.NewRequestWithContext(ctx, http.MethodPost, c.Bridge, bytes.NewReader(payload))
	if err != nil {
		return 503, []byte(`{"error":"Agent unavailable"}`)
	}
	r.Header.Set("Authorization", "Bearer "+c.BridgeToken)
	r.Header.Set("X-OpenCoT-Peer", token)
	res, err := httpClient.Do(r)
	if err != nil {
		return 503, []byte(`{"error":"Agent unavailable"}`)
	}
	defer res.Body.Close()
	data, err := io.ReadAll(io.LimitReader(res.Body, (3<<20)+1))
	if err != nil || len(data) > 3<<20 || !json.Valid(data) {
		return 503, []byte(`{"error":"Agent response unavailable"}`)
	}
	return res.StatusCode, data
}
