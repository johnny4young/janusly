// Supabase Auth API verification over plain HTTP — no SDK. The contract
// calls supabase.auth.getUser(token), which is GET {SUPABASE_URL}/auth/v1/user
// with the project key as apikey and the user token as Bearer; the runtime
// performs the same request directly.
package auth

import (
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"net/http"
	"slices"
	"strings"
	"sync"
	"time"

	"golang.org/x/sync/singleflight"

	"github.com/johnny4young/janusly/internal/httpjson"
)

// Redirects are refused outright: Go strips Authorization on a cross-host hop
// but not the custom apikey header, so a redirect from a misconfigured or
// hostile SUPABASE_URL would leak the service-role key.
var supabaseHTTPClient = &http.Client{
	Timeout: 10 * time.Second,
	CheckRedirect: func(*http.Request, []*http.Request) error {
		return http.ErrUseLastResponse
	},
}

const (
	supabaseUserResponseMaxBytes = 64 << 10
	supabaseCacheTTL             = 20 * time.Second
	supabaseCacheMaxEntries      = 1024
)

type supabaseCacheEntry struct {
	userID    string
	email     string
	expiresAt time.Time
}

var (
	supabaseCacheMu sync.RWMutex
	supabaseCache   = map[[32]byte]supabaseCacheEntry{}
	supabaseGroup   singleflight.Group
	supabaseNow     = time.Now
)

func supabaseCacheKey(baseURL, apiKey, token string) [32]byte {
	h := sha256.New()
	_, _ = h.Write([]byte(baseURL))
	_, _ = h.Write([]byte{0})
	_, _ = h.Write([]byte(apiKey))
	_, _ = h.Write([]byte{0})
	_, _ = h.Write([]byte(token))
	var out [32]byte
	h.Sum(out[:0])
	return out
}

// jwtExpClaim reads the unverified `exp` claim strictly to cap our local cache
// TTL after Supabase has already verified the token. Never used for trust.
func jwtExpClaim(token string) (time.Time, bool) {
	first := strings.IndexByte(token, '.')
	if first <= 0 {
		return time.Time{}, false
	}
	rest := token[first+1:]
	second := strings.IndexByte(rest, '.')
	if second <= 0 {
		return time.Time{}, false
	}
	raw, err := base64.RawURLEncoding.DecodeString(rest[:second])
	if err != nil {
		return time.Time{}, false
	}
	var claims struct {
		Exp int64 `json:"exp"`
	}
	if json.Unmarshal(raw, &claims) != nil || claims.Exp <= 0 {
		return time.Time{}, false
	}
	return time.Unix(claims.Exp, 0), true
}

func evictSupabaseCacheLocked(now time.Time) {
	for k, v := range supabaseCache {
		if !now.Before(v.expiresAt) {
			delete(supabaseCache, k)
		}
	}
	if len(supabaseCache) < supabaseCacheMaxEntries {
		return
	}
	// Evict the soonest-expiring half to avoid thundering-herd full-cache flushes.
	type pair struct {
		key [32]byte
		exp time.Time
	}
	items := make([]pair, 0, len(supabaseCache))
	for k, v := range supabaseCache {
		items = append(items, pair{key: k, exp: v.expiresAt})
	}
	slices.SortFunc(items, func(a, b pair) int { return a.exp.Compare(b.exp) })
	for _, item := range items[:len(items)/2] {
		delete(supabaseCache, item.key)
	}
}

func verifySupabaseUser(ctx context.Context, baseURL, apiKey, token string) (string, string, bool) {
	if baseURL == "" || apiKey == "" || token == "" {
		return "", "", false
	}
	key := supabaseCacheKey(baseURL, apiKey, token)
	now := supabaseNow()
	supabaseCacheMu.RLock()
	if entry, ok := supabaseCache[key]; ok && now.Before(entry.expiresAt) {
		supabaseCacheMu.RUnlock()
		return entry.userID, entry.email, true
	}
	supabaseCacheMu.RUnlock()

	type lookupResult struct {
		userID string
		email  string
		ok     bool
	}
	ch := supabaseGroup.DoChan(hex.EncodeToString(key[:]), func() (any, error) {
		lookupCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), supabaseHTTPClient.Timeout)
		defer cancel()
		req, err := http.NewRequestWithContext(lookupCtx, http.MethodGet,
			strings.TrimRight(baseURL, "/")+"/auth/v1/user", nil)
		if err != nil {
			return lookupResult{}, nil
		}
		req.Header.Set("apikey", apiKey)
		req.Header.Set("Authorization", "Bearer "+token)
		res, err := supabaseHTTPClient.Do(req)
		if err != nil {
			return lookupResult{}, nil
		}
		defer func() { _ = res.Body.Close() }()
		if res.StatusCode != http.StatusOK {
			return lookupResult{}, nil
		}
		var payload struct {
			ID    string `json:"id"`
			Email string `json:"email"`
		}
		if err := httpjson.Decode(res.Body, supabaseUserResponseMaxBytes, &payload); err != nil || payload.ID == "" {
			return lookupResult{}, nil
		}
		email := strings.ToLower(payload.Email)
		writeNow := supabaseNow()
		expiresAt := writeNow.Add(supabaseCacheTTL)
		if jwtExp, hasExp := jwtExpClaim(token); hasExp && jwtExp.Before(expiresAt) {
			expiresAt = jwtExp
		}
		if writeNow.Before(expiresAt) {
			supabaseCacheMu.Lock()
			if len(supabaseCache) >= supabaseCacheMaxEntries {
				evictSupabaseCacheLocked(writeNow)
			}
			supabaseCache[key] = supabaseCacheEntry{userID: payload.ID, email: email, expiresAt: expiresAt}
			supabaseCacheMu.Unlock()
		}
		return lookupResult{userID: payload.ID, email: email, ok: true}, nil
	})
	select {
	case <-ctx.Done():
		return "", "", false
	case res := <-ch:
		got, _ := res.Val.(lookupResult)
		return got.userID, got.email, got.ok
	}
}
