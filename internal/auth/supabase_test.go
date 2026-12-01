package auth

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

func resetSupabaseCache() {
	supabaseCacheMu.Lock()
	clear(supabaseCache)
	supabaseCacheMu.Unlock()
}

func TestVerifySupabaseRejectsOversizedResponse(t *testing.T) {
	resetSupabaseCache()
	t.Cleanup(resetSupabaseCache)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"id":"` + strings.Repeat("x", supabaseUserResponseMaxBytes) + `"}`))
	}))
	t.Cleanup(server.Close)

	if _, _, ok := verifySupabaseUser(context.Background(), server.URL, "project-key", "user-token"); ok {
		t.Fatal("oversized Supabase response must fail closed")
	}
}

func TestVerifySupabaseCachesPositiveLookupsBriefly(t *testing.T) {
	resetSupabaseCache()
	origNow := supabaseNow
	t.Cleanup(func() {
		supabaseNow = origNow
		resetSupabaseCache()
	})
	now := time.Date(2026, 11, 30, 12, 0, 0, 0, time.UTC)
	supabaseNow = func() time.Time { return now }

	var hits atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hits.Add(1)
		if r.Header.Get("Authorization") == "Bearer bad-token" {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"id":"usr-1","email":"Alice@Example.com"}`))
	}))
	t.Cleanup(server.Close)

	id, email, ok := verifySupabaseUser(context.Background(), server.URL, "project-key", "good-token")
	if !ok || id != "usr-1" || email != "alice@example.com" || hits.Load() != 1 {
		t.Fatalf("first call: ok=%v id=%q email=%q hits=%d", ok, id, email, hits.Load())
	}
	// Second call within TTL uses cache.
	now = now.Add(10 * time.Second)
	id, email, ok = verifySupabaseUser(context.Background(), server.URL, "project-key", "good-token")
	if !ok || id != "usr-1" || email != "alice@example.com" || hits.Load() != 1 {
		t.Fatalf("cached call: ok=%v id=%q email=%q hits=%d", ok, id, email, hits.Load())
	}
	// Past TTL refreshes from Supabase.
	now = now.Add(supabaseCacheTTL)
	if _, _, ok := verifySupabaseUser(context.Background(), server.URL, "project-key", "good-token"); !ok || hits.Load() != 2 {
		t.Fatalf("expired call: ok=%v hits=%d", ok, hits.Load())
	}
	// Failed verifications are never cached.
	for range 2 {
		if _, _, ok := verifySupabaseUser(context.Background(), server.URL, "project-key", "bad-token"); ok {
			t.Fatal("bad token must fail")
		}
	}
	if hits.Load() != 4 {
		t.Fatalf("invalid tokens must not be cached: hits=%d", hits.Load())
	}
}
