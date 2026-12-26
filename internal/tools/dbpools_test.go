package tools

import (
	"context"
	"errors"
	"strings"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/prometheus/client_golang/prometheus/testutil"
)

func TestDbPoolConfigurationAndCanceledAdmission(t *testing.T) {
	cache := testDBPools(t, 25)
	defer cache.Close()
	// Pool creation is lazy, so this tests policy without contacting a server.
	const dsn = "postgres://test:test@127.0.0.1:1/test?pool_max_conns=50&pool_min_conns=20&pool_min_idle_conns=20"
	lease, err := cache.acquire(t.Context(), "org", "db", dsn)
	if err != nil {
		t.Fatal(err)
	}
	defer lease.Release()
	config := lease.pool.Config()
	if config.MaxConns != 1 || config.MinConns != 0 || config.MinIdleConns != 0 || config.ConnConfig.ConnectTimeout != 10*time.Second {
		t.Fatal("credential parameters overrode physical pool limits")
	}
	canceled, cancel := context.WithCancel(t.Context())
	cancel()
	if _, err := cache.acquire(canceled, "org", "db", dsn); !errors.Is(err, context.Canceled) {
		t.Fatalf("canceled warm admission: %v", err)
	}
	if _, err := cache.acquire(canceled, "org", "new", dsn); !errors.Is(err, context.Canceled) {
		t.Fatalf("canceled new admission: %v", err)
	}
	lease.Release()
	cache.Close()
	if _, err := cache.acquire(t.Context(), "org", "db", dsn); !errors.Is(err, errDbPoolsClosed) {
		t.Fatalf("terminal shutdown: %v", err)
	}
}

func TestDbPoolInvalidRotationKeepsCachedPool(t *testing.T) {
	cache := testDBPools(t, 25)
	const dsn = "postgres://test:test@127.0.0.1:1/test"
	first, err := cache.acquire(t.Context(), "org", "db", dsn)
	if err != nil {
		t.Fatal(err)
	}
	first.Release()
	if _, err := cache.acquire(t.Context(), "org", "db", "postgres://%zz"); err == nil || err.Error() != "invalid postgres credential value" {
		t.Fatalf("invalid rotation: %v", err)
	}
	warm, err := cache.acquire(t.Context(), "org", "db", dsn)
	if err != nil {
		t.Fatal(err)
	}
	defer warm.Release()
	if warm.pool != first.pool {
		t.Fatal("invalid rotation retired the cached pool")
	}
}

func testDBPools(t *testing.T, maxPools int) *DBPools {
	t.Helper()
	pools, err := NewDBPools(maxPools)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(pools.Close)
	return pools
}

func TestDBPoolsOwnImmutableIndependentBudgets(t *testing.T) {
	const dsn = "postgres://test:test@127.0.0.1:1/test"
	baseline := testutil.ToFloat64(metricDbToolPools)
	first, second := testDBPools(t, 1), testDBPools(t, 2)
	t.Setenv("JANUSLY_DB_TOOL_MAX_PROCESS_POOLS", "500")
	a, err := first.acquire(t.Context(), "a", "db", dsn)
	if err != nil {
		t.Fatal(err)
	}
	a.Release()
	unexpected, err := first.acquire(t.Context(), "b", "db", dsn)
	if unexpected != nil {
		unexpected.Release()
	}
	if !errors.Is(err, errDbPoolExhausted) {
		t.Fatalf("env changed captured cap: %v", err)
	}
	for _, org := range []string{"a", "b"} {
		lease, err := second.acquire(t.Context(), org, "db", dsn)
		if err != nil {
			t.Fatal(err)
		}
		lease.Release()
	}
	if got := testutil.ToFloat64(metricDbToolPools); got != baseline+3 {
		t.Fatalf("aggregate gauge=%v", got)
	}
	first.Close()
	if got := testutil.ToFloat64(metricDbToolPools); got != baseline+2 {
		t.Fatalf("one owner erased another owner's gauge=%v", got)
	}
	warm, err := second.acquire(t.Context(), "a", "db", dsn)
	if err != nil {
		t.Fatalf("closing first owner closed second: %v", err)
	}
	warm.Release()
	second.Close()
	if got := testutil.ToFloat64(metricDbToolPools); got != baseline {
		t.Fatalf("leaked pools=%v", got)
	}
	for _, invalid := range []int{-1, 0, 501} {
		if pools, err := NewDBPools(invalid); err == nil || pools != nil {
			t.Fatalf("accepted invalid cap=%d", invalid)
		}
	}
}

func TestDBToolWithoutPoolOwnerFailsBeforeCredentialGate(t *testing.T) {
	called := false
	deps := &IntegrationDeps{Gate: func(context.Context, string, string, string, int) (string, string) { called = true; return "", "" }}
	result := executeDbTool(t.Context(), "db.query.read", map[string]any{"credential": "db", "sql": "select 1"}, deps)
	if result["ok"] != false || result["error"] != "external database pools not configured" || called {
		t.Fatalf("missing pool owner did not fail closed: %v gate=%v", result, called)
	}
}

func TestDbPoolConfigRejectsUnsafeDSNsAndPinsDialer(t *testing.T) {
	rejected := []string{
		"host=127.0.0.1 dbname=app",
		"postgres:///var/run/postgresql/app",
		"postgres://user:pass@db.example.com:5432/app?servicefile=/etc/passwd",
		"postgres://user:pass@db.example.com:5432/app?passfile=/etc/shadow",
		"postgres://user:pass@db.example.com:5432/app?sslcert=/etc/ssl/private.pem",
		"postgres://user:pass@db.example.com:5432/app?sslkey=/etc/ssl/private.key",
		"postgres://user:pass@db.example.com:5432/app?sslrootcert=/etc/ssl/ca.pem",
		"postgres://user:pass@db.example.com:5432/app?host=/var/run/postgresql",
		"postgres://user:pass@a.example.com:5432,b.example.com:5432/app",
	}
	for _, dsn := range rejected {
		if _, err := dbToolPoolConfig(dsn); err == nil {
			t.Fatalf("expected DSN to be rejected: %s", dsn)
		}
	}
	cfg, err := dbToolPoolConfig("postgres://user:pass@127.0.0.1:5432/app?sslmode=disable")
	if err != nil {
		t.Fatalf("valid URL DSN rejected: %v", err)
	}
	if cfg.ConnConfig.DialFunc == nil {
		t.Fatal("expected SSRF/DNS-pinned DialFunc on external db pool config")
	}
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "false")
	if _, err := cfg.ConnConfig.DialFunc(t.Context(), "tcp", "127.0.0.1:5432"); err == nil {
		t.Fatal("DialFunc must block private/loopback addresses by default")
	}
}

func TestDBPoolsEvictStaleIdleEntryAtGlobalCap(t *testing.T) {
	const dsn = "postgres://test:test@127.0.0.1:1/test"
	now := time.Date(2026, 12, 26, 12, 0, 0, 0, time.UTC)
	cache := testDBPools(t, 1)
	cache.idleTTL = 10 * time.Minute
	cache.now = func() time.Time { return now }

	first, err := cache.acquire(t.Context(), "org-a", "db", dsn)
	if err != nil {
		t.Fatal(err)
	}
	first.Release()

	// Before idleTTL elapses, another org cannot steal a recently used slot.
	now = now.Add(5 * time.Minute)
	if _, err := cache.acquire(t.Context(), "org-b", "db", dsn); !errors.Is(err, errDbPoolExhausted) {
		t.Fatalf("expected exhaustion before idleTTL, got %v", err)
	}

	// Once idleTTL elapses, another org reclaims the abandoned idle slot.
	now = now.Add(6 * time.Minute)
	second, err := cache.acquire(t.Context(), "org-b", "db", dsn)
	if err != nil {
		t.Fatalf("expected stale idle pool eviction, got %v", err)
	}
	second.Release()
}

func TestTruncateUTF8PreservesValidEncoding(t *testing.T) {
	// 3-byte Euro sign repeated across boundary.
	raw := strings.Repeat("€", 105)
	got := truncateUTF8(raw, 300)
	if len(got) > 300 || !utf8.ValidString(got) {
		t.Fatalf("invalid UTF-8 after truncation: len=%d valid=%v", len(got), utf8.ValidString(got))
	}
	got = truncateUTF8(raw, 301)
	if len(got) != 300 || !utf8.ValidString(got) {
		t.Fatalf("expected boundary walk-back to 300 bytes, got len=%d valid=%v", len(got), utf8.ValidString(got))
	}
}
