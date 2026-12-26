// Browser-facing header policy, implements the contract's http.ts /
// server.ts: origins echo ONLY when allowlisted (API_ALLOWED_ORIGINS, same
// env, same Vite-dev defaults) alongside Allow-Credentials; the method,
// header and expose lists are the contract's verbatim; OPTIONS preflights
// answer 204 with the full dict; and an inbound X-Request-Id is honored so
// traces stitch across the stack.
package httpapi

import (
	"context"
	"net"
	"net/http"
	"net/url"
	"os"
	"regexp"
	"strings"
	"sync"

	"github.com/johnny4young/janusly/internal/config"

	"github.com/google/uuid"
)

const defaultAllowedOrigins = "http://localhost:5173,http://127.0.0.1:5173,http://localhost:5174,http://127.0.0.1:5174"

type requestIDKey struct{}

var requestIDPattern = regexp.MustCompile(`^[A-Za-z0-9._-]{1,128}$`)

func webBaseOrigin() string {
	raw := strings.TrimSpace(os.Getenv("JANUSLY_WEB_BASE_URL"))
	if raw == "" {
		return ""
	}
	parsed, err := url.Parse(raw)
	if err != nil || parsed.Host == "" || parsed.User != nil {
		return ""
	}
	scheme := strings.ToLower(parsed.Scheme)
	if scheme != "http" && scheme != "https" {
		return ""
	}
	host := strings.ToLower(parsed.Hostname())
	if host == "" {
		return ""
	}
	port := parsed.Port()
	if (scheme == "http" && port == "80") || (scheme == "https" && port == "443") {
		port = ""
	}
	if port != "" {
		host = net.JoinHostPort(host, port)
	} else if strings.Contains(host, ":") {
		host = "[" + host + "]"
	}
	return scheme + "://" + host
}

func allowedOrigins() []string {
	configured := strings.TrimSpace(os.Getenv("API_ALLOWED_ORIGINS"))
	// The Vite dev origins are a development default only: in production a
	// local page must not ride a signed-in session past CORS and CSRF.
	if configured == "" && !config.IsProduction(nil) {
		configured = defaultAllowedOrigins
	}
	parts := strings.Split(configured, ",")
	out := make([]string, 0, len(parts)+1)
	seen := make(map[string]bool, len(parts)+1)
	for _, part := range parts {
		if trimmed := strings.TrimSpace(part); trimmed != "" && !seen[trimmed] {
			out = append(out, trimmed)
			seen[trimmed] = true
		}
	}
	// Same-origin browser requests from JANUSLY_WEB_BASE_URL are always allowed
	// so production SSO cookie sessions work without duplicating API_ALLOWED_ORIGINS.
	if base := webBaseOrigin(); base != "" && !seen[base] {
		out = append(out, base)
	}
	return out
}

func isAllowedRequestOrigin(origin string) bool {
	if origin == "" {
		return false
	}
	policy := currentBrowserHeaderPolicy()
	return policy.allowWildcard || policy.allowedSet[origin]
}

func resolveRequestID(inbound string) string {
	trimmed := strings.TrimSpace(inbound)
	if requestIDPattern.MatchString(trimmed) {
		return trimmed
	}
	return uuid.NewString()
}

func browserConnectSources() string {
	sources := []string{"'self'", "https:", "wss:"}
	seen := map[string]bool{"'self'": true, "https:": true, "wss:": true}
	for raw := range strings.SplitSeq(os.Getenv("JANUSLY_BROWSER_CONNECT_ORIGINS"), ",") {
		candidate := strings.TrimSpace(raw)
		if candidate == "" {
			continue
		}
		parsed, err := url.Parse(candidate)
		if err != nil || parsed.Scheme != "http" || parsed.Host == "" || parsed.User != nil ||
			(parsed.Path != "" && parsed.Path != "/") || parsed.RawQuery != "" || parsed.Fragment != "" {
			continue
		}
		hostname := strings.ToLower(parsed.Hostname())
		ip := net.ParseIP(hostname)
		if hostname != "localhost" && (ip == nil || !ip.IsLoopback()) {
			continue
		}
		origin := parsed.Scheme + "://" + parsed.Host
		if !seen[origin] {
			sources = append(sources, origin)
			seen[origin] = true
		}
	}
	return strings.Join(sources, " ")
}

type browserHeaderEnvKey struct {
	allowedOrigins string
	webBaseURL     string
	connectOrigins string
	production     bool
}

type browserHeaderPolicy struct {
	key            browserHeaderEnvKey
	allowedSet     map[string]bool
	allowWildcard  bool
	cspHeaderValue string
}

var (
	browserHeaderCacheMu sync.RWMutex
	browserHeaderCache   *browserHeaderPolicy
)

func currentBrowserHeaderPolicy() *browserHeaderPolicy {
	key := browserHeaderEnvKey{
		allowedOrigins: os.Getenv("API_ALLOWED_ORIGINS"),
		webBaseURL:     os.Getenv("JANUSLY_WEB_BASE_URL"),
		connectOrigins: os.Getenv("JANUSLY_BROWSER_CONNECT_ORIGINS"),
		production:     config.IsProduction(nil),
	}
	browserHeaderCacheMu.RLock()
	cached := browserHeaderCache
	browserHeaderCacheMu.RUnlock()
	if cached != nil && cached.key == key {
		return cached
	}

	origins := allowedOrigins()
	allowedSet := make(map[string]bool, len(origins))
	allowWildcard := false
	for _, candidate := range origins {
		if candidate == "*" && !key.production {
			allowWildcard = true
			continue
		}
		allowedSet[candidate] = true
	}
	policy := &browserHeaderPolicy{
		key:            key,
		allowedSet:     allowedSet,
		allowWildcard:  allowWildcard,
		cspHeaderValue: "default-src 'self'; base-uri 'none'; object-src 'none'; frame-ancestors 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src " + browserConnectSources() + "; form-action 'self'",
	}
	browserHeaderCacheMu.Lock()
	browserHeaderCache = policy
	browserHeaderCacheMu.Unlock()
	return policy
}

// WithBrowserHeaders wraps a handler with the contract's CORS + request-id
// policy. Handlers read the resolved id via requestIDFrom.
func WithBrowserHeaders(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		requestID := resolveRequestID(r.Header.Get("x-request-id"))
		origin := r.Header.Get("Origin")
		policy := currentBrowserHeaderPolicy()

		headers := w.Header()
		originAllowed := origin != "" && (policy.allowWildcard || policy.allowedSet[origin])
		if originAllowed {
			headers.Set("Access-Control-Allow-Origin", origin)
			headers.Set("Access-Control-Allow-Credentials", "true")
		}
		headers.Set("Access-Control-Allow-Methods", "GET,POST,PUT,DELETE,OPTIONS")
		headers.Set("Access-Control-Allow-Headers",
			"Content-Type, Authorization, x-org-id, x-user-id, x-janusly-csrf, x-request-id, Accept-Language, Last-Event-ID")
		headers.Set("Access-Control-Expose-Headers", "Content-Disposition, X-Request-Id, X-Janusly-Truncated")
		headers.Set("X-Request-Id", requestID)
		headers.Set("Vary", "Origin")
		headers.Set("X-Content-Type-Options", "nosniff")
		if policy.key.production {
			// TLS terminates at the platform edge; the browser still needs
			// to be told never to try plain HTTP against this origin.
			headers.Set("Strict-Transport-Security", "max-age=31536000; includeSubDomains")
		}
		headers.Set("X-Frame-Options", "DENY")
		headers.Set("Referrer-Policy", "strict-origin-when-cross-origin")
		headers.Set("Permissions-Policy", "camera=(), microphone=(), geolocation=()")
		headers.Set("Content-Security-Policy", policy.cspHeaderValue)

		if r.Method == http.MethodOptions {
			w.WriteHeader(http.StatusNoContent)
			return
		}
		next.ServeHTTP(w, r.WithContext(
			context.WithValue(r.Context(), requestIDKey{}, requestID)))
	})
}

// requestIDFrom returns the middleware-resolved id, or a fresh one for
// callers outside the wrapped handler (tests hitting handlers directly).
func requestIDFrom(r *http.Request) string {
	if id, ok := r.Context().Value(requestIDKey{}).(string); ok {
		return id
	}
	return uuid.NewString()
}
