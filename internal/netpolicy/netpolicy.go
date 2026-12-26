package netpolicy

import (
	"context"
	"errors"
	"fmt"
	"net"
	"net/netip"
	"os"
	"slices"
	"strings"
)

const maxPinnedIPs = 8

var privateHostnames = map[string]bool{
	"localhost":             true,
	"localhost.localdomain": true,
}

var blockedIPPrefixes = []netip.Prefix{
	// IPv4 private, loopback, CGNAT, link-local/metadata, 6to4 relay, benchmark, documentation, multicast and reserved.
	netip.MustParsePrefix("0.0.0.0/8"),
	netip.MustParsePrefix("10.0.0.0/8"),
	netip.MustParsePrefix("100.64.0.0/10"),
	netip.MustParsePrefix("127.0.0.0/8"),
	netip.MustParsePrefix("169.254.0.0/16"),
	netip.MustParsePrefix("172.16.0.0/12"),
	netip.MustParsePrefix("192.0.0.0/24"),
	netip.MustParsePrefix("192.0.2.0/24"),
	netip.MustParsePrefix("192.88.99.0/24"),
	netip.MustParsePrefix("192.168.0.0/16"),
	netip.MustParsePrefix("198.18.0.0/15"),
	netip.MustParsePrefix("198.51.100.0/24"),
	netip.MustParsePrefix("203.0.113.0/24"),
	netip.MustParsePrefix("224.0.0.0/4"),
	netip.MustParsePrefix("240.0.0.0/4"),
	// IPv6 deprecated IPv4-compatible/unspecified/loopback, SIIT, NAT64, discard, Teredo, benchmark, ORCHID, docs, 6to4, ULA, link/site-local, multicast.
	netip.MustParsePrefix("::/96"),
	netip.MustParsePrefix("::ffff:0:0:0/96"),
	netip.MustParsePrefix("64:ff9b::/96"),
	netip.MustParsePrefix("64:ff9b:1::/48"),
	netip.MustParsePrefix("100::/64"),
	netip.MustParsePrefix("2001::/32"),
	netip.MustParsePrefix("2001:2::/48"),
	netip.MustParsePrefix("2001:10::/28"),
	netip.MustParsePrefix("2001:20::/28"),
	netip.MustParsePrefix("2001:db8::/32"),
	netip.MustParsePrefix("2002::/16"),
	netip.MustParsePrefix("3fff::/20"),
	netip.MustParsePrefix("fc00::/7"),
	netip.MustParsePrefix("fe80::/10"),
	netip.MustParsePrefix("fec0::/10"),
	netip.MustParsePrefix("ff00::/8"),
}

// NormalizeHostname lowercases a host, strips IPv6 brackets, and removes a trailing dot.
func NormalizeHostname(hostname string) string {
	h := strings.ToLower(hostname)
	h = strings.TrimPrefix(h, "[")
	h = strings.TrimSuffix(h, "]")
	return strings.TrimSuffix(h, ".")
}

// IsPrivateIP reports whether ip falls in a blocked private, loopback, link-local,
// metadata, documentation, or reserved range (including IPv4-mapped IPv6).
func IsPrivateIP(ip net.IP) bool {
	addr, ok := netip.AddrFromSlice(ip)
	if !ok {
		return true
	}
	addr = addr.Unmap()
	for _, prefix := range blockedIPPrefixes {
		if prefix.Contains(addr) {
			return true
		}
	}
	return false
}

// IsPrivateHostname reports whether hostname names a loopback alias or a blocked IP literal.
func IsPrivateHostname(hostname string) bool {
	normalized := NormalizeHostname(hostname)
	if normalized == "" || privateHostnames[normalized] || strings.HasSuffix(normalized, ".localhost") {
		return true
	}
	ip := net.ParseIP(normalized)
	return ip != nil && IsPrivateIP(ip)
}

// AllowPrivateTargets reports whether ALLOW_PRIVATE_HTTP_TARGETS opts out of SSRF blocking.
func AllowPrivateTargets() bool {
	return os.Getenv("ALLOW_PRIVATE_HTTP_TARGETS") == "true"
}

// ResolveIPs resolves host to validated public IPs (or dials directly when allowPrivate is true).
func ResolveIPs(
	ctx context.Context,
	host string,
	resolve func(context.Context, string) ([]net.IP, error),
) ([]net.IP, error) {
	normalized := NormalizeHostname(host)
	if IsPrivateHostname(normalized) {
		return nil, fmt.Errorf("target is private and blocked: %s", host)
	}
	if ip := net.ParseIP(normalized); ip != nil {
		return []net.IP{ip}, nil
	}
	if resolve == nil {
		resolve = func(ctx context.Context, h string) ([]net.IP, error) {
			return net.DefaultResolver.LookupIP(ctx, "ip", h)
		}
	}
	ips, err := resolve(ctx, normalized)
	if err != nil || len(ips) == 0 {
		return nil, fmt.Errorf("target did not resolve to any address: %s", host)
	}
	if slices.ContainsFunc(ips, IsPrivateIP) {
		return nil, fmt.Errorf("target resolves to a private address and is blocked: %s", host)
	}
	return ips[:min(len(ips), maxPinnedIPs)], nil
}

// DialPinned resolves host once, blocks private/loopback/metadata addresses unless
// allowPrivate is true, and dials only the validated IP literal to prevent DNS rebinding.
func DialPinned(
	ctx context.Context,
	network, addr string,
	resolve func(context.Context, string) ([]net.IP, error),
	allowPrivate func() bool,
) (net.Conn, error) {
	if allowPrivate == nil {
		allowPrivate = AllowPrivateTargets
	}
	dialer := &net.Dialer{}
	if allowPrivate() {
		return dialer.DialContext(ctx, network, addr)
	}
	host, port, err := net.SplitHostPort(addr)
	if err != nil {
		return nil, err
	}
	ips, err := ResolveIPs(ctx, host, resolve)
	if err != nil {
		return nil, err
	}
	var lastErr error
	for _, ip := range ips {
		if ctxErr := ctx.Err(); ctxErr != nil {
			return nil, ctxErr
		}
		conn, err := dialer.DialContext(ctx, network, net.JoinHostPort(ip.String(), port))
		if err == nil {
			return conn, nil
		}
		lastErr = err
	}
	if lastErr == nil {
		return nil, errors.New("no validated address available to dial")
	}
	return nil, lastErr
}
