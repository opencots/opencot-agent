// SPDX-License-Identifier: MIT
package main

import (
	"context"
	"errors"
	"net"
	"net/netip"
	"os"
	"os/signal"
	"syscall"
	"time"

	"github.com/pion/logging"
	"github.com/pion/turn/v5"
)

type turnConfig struct {
	Listen   string `json:"listen"`
	Realm    string `json:"realm"`
	Secret   string `json:"secret"`
	FirstUDP uint16 `json:"firstUDP"`
	LastUDP  uint16 `json:"lastUDP"`
}

var reservedPeers = []netip.Prefix{
	netip.MustParsePrefix("0.0.0.0/8"), netip.MustParsePrefix("100.64.0.0/10"), netip.MustParsePrefix("192.0.0.0/24"),
	netip.MustParsePrefix("192.0.2.0/24"), netip.MustParsePrefix("198.18.0.0/15"), netip.MustParsePrefix("198.51.100.0/24"),
	netip.MustParsePrefix("203.0.113.0/24"), netip.MustParsePrefix("240.0.0.0/4"),
}

func publicPeer(_ net.Addr, ip net.IP) bool {
	addr, ok := netip.AddrFromSlice(ip)
	addr = addr.Unmap()
	if !ok || !addr.Is4() || !addr.IsGlobalUnicast() || addr.IsPrivate() || addr.IsLoopback() {
		return false
	}
	for _, prefix := range reservedPeers {
		if prefix.Contains(addr) {
			return false
		}
	}
	return true
}

func runTURN(c turnConfig) error {
	host, _, err := net.SplitHostPort(c.Listen)
	ip := net.ParseIP(host)
	if err != nil || !publicPeer(nil, ip) || c.Realm == "" || len(c.Secret) < 32 || c.FirstUDP < 1024 || c.FirstUDP > c.LastUDP || c.LastUDP-c.FirstUDP > 255 {
		return errors.New("invalid public TURN configuration")
	}
	udp, err := net.ListenPacket("udp4", c.Listen)
	if err != nil {
		return err
	}
	defer udp.Close()
	tcp, err := net.Listen("tcp4", c.Listen)
	if err != nil {
		return err
	}
	defer tcp.Close()
	loggers := logging.NewDefaultLoggerFactory()
	allocation := func() *turn.RelayAddressGeneratorPortRange {
		return &turn.RelayAddressGeneratorPortRange{RelayAddress: ip, Address: host, MinPort: c.FirstUDP, MaxPort: c.LastUDP, MaxRetries: 32}
	}
	server, err := turn.NewServer(turn.ServerConfig{
		Realm: c.Realm, LoggerFactory: loggers, AllocationLifetime: 5 * time.Minute,
		AuthHandler:       turn.LongTermTURNRESTAuthHandler(c.Secret, loggers.NewLogger("turn-auth")),
		PacketConnConfigs: []turn.PacketConnConfig{{PacketConn: udp, RelayAddressGenerator: allocation(), PermissionHandler: publicPeer}},
		ListenerConfigs:   []turn.ListenerConfig{{Listener: tcp, RelayAddressGenerator: allocation(), PermissionHandler: publicPeer}},
	})
	if err != nil {
		return err
	}
	defer server.Close()
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	<-ctx.Done()
	return nil
}
