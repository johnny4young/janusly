package netpolicy

import (
	"context"
	"net"
	"strings"
	"testing"
)

func TestIsPrivateIPAndHostname(t *testing.T) {
	blocked := []string{
		"127.0.0.1", "10.0.0.1", "169.254.169.254", "172.16.0.1",
		"192.168.1.1", "100.64.0.1", "::1", "::ffff:127.0.0.1", "fc00::1", "fe80::1",
	}
	for _, raw := range blocked {
		ip := net.ParseIP(raw)
		if ip == nil || !IsPrivateIP(ip) {
			t.Fatalf("expected %s to be blocked", raw)
		}
		if !IsPrivateHostname(raw) {
			t.Fatalf("expected hostname %s to be blocked", raw)
		}
	}
	for _, alias := range []string{"localhost", "LOCALHOST.", "sub.localhost", "localhost.localdomain", ""} {
		if !IsPrivateHostname(alias) {
			t.Fatalf("expected alias %q to be blocked", alias)
		}
	}
	if IsPrivateIP(net.ParseIP("93.184.216.34")) {
		t.Fatal("public IP must not be classified as private")
	}
	if IsPrivateHostname("db.example.com") {
		t.Fatal("public hostname must not be classified as private")
	}
}

func TestDialPinnedRefusesPrivateAndRebinding(t *testing.T) {
	_, err := DialPinned(t.Context(), "tcp", "127.0.0.1:5432", nil, func() bool { return false })
	if err == nil || !strings.Contains(err.Error(), "private") {
		t.Fatalf("expected loopback dial rejection, got %v", err)
	}
	_, err = DialPinned(t.Context(), "tcp", "169.254.169.254:5432", nil, func() bool { return false })
	if err == nil || !strings.Contains(err.Error(), "private") {
		t.Fatalf("expected metadata dial rejection, got %v", err)
	}
	mixedResolver := func(context.Context, string) ([]net.IP, error) {
		return []net.IP{net.ParseIP("93.184.216.34"), net.ParseIP("10.0.0.5")}, nil
	}
	_, err = DialPinned(t.Context(), "tcp", "db.example.com:5432", mixedResolver, func() bool { return false })
	if err == nil || !strings.Contains(err.Error(), "private") {
		t.Fatalf("expected mixed public/private DNS rejection, got %v", err)
	}
}
