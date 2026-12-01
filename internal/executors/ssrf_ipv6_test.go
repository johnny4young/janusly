package executors

import (
	"net"
	"testing"
)

func TestIsPrivateIPBlocksReservedIPv6AndIPv4Ranges(t *testing.T) {
	blocked := []string{
		"127.0.0.1",
		"10.0.0.1",
		"169.254.169.254",
		"198.18.0.1",
		"198.19.255.254",
		"::1",
		"::",
		"::127.0.0.1",
		"::ffff:127.0.0.1",
		"::ffff:0:127.0.0.1",
		"192.88.99.1",
		"fe80::1",
		"fe81::1",
		"febf::1",
		"fec0::1",
		"fc00::1",
		"fd12:3456::1",
		"64:ff9b::127.0.0.1",
		"2002:7f00:0001::",
		"2001::1",
		"2001:2::1",
		"2001:10::1",
		"2001:db8::1",
		"3fff::1",
		"ff02::1",
	}
	for _, raw := range blocked {
		ip := net.ParseIP(raw)
		if ip == nil {
			t.Fatalf("bad test ip %q", raw)
		}
		if !IsPrivateIP(ip) {
			t.Fatalf("IsPrivateIP(%s) = false, want true", raw)
		}
	}
	allowed := []string{
		"1.1.1.1",
		"8.8.8.8",
		"93.184.216.34",
		"2606:4700:4700::1111",
		"2001:4860:4860::8888",
	}
	for _, raw := range allowed {
		ip := net.ParseIP(raw)
		if ip == nil {
			t.Fatalf("bad test ip %q", raw)
		}
		if IsPrivateIP(ip) {
			t.Fatalf("IsPrivateIP(%s) = true, want false", raw)
		}
	}
}
