package httpapi

import "testing"

// The "*" origin is a development convenience. It must be refused under every
// spelling of production that the boot gate accepts, or the wildcard rides
// alongside Access-Control-Allow-Credentials in a deployment that believes it
// is gated.
func TestWildcardOriginRefusedUnderEveryProductionSpelling(t *testing.T) {
	t.Setenv("API_ALLOWED_ORIGINS", "*")
	for _, value := range []string{"production", "Production", " production "} {
		t.Setenv("JANUSLY_ENV", value)
		if isAllowedRequestOrigin("https://attacker.example") {
			t.Fatalf("JANUSLY_ENV=%q must refuse the wildcard origin", value)
		}
	}
	t.Setenv("JANUSLY_ENV", "development")
	if !isAllowedRequestOrigin("https://attacker.example") {
		t.Fatal("development keeps the wildcard convenience")
	}
}

func TestWebBaseURLAllowedSameOriginInProduction(t *testing.T) {
	t.Setenv("JANUSLY_ENV", "production")
	t.Setenv("API_ALLOWED_ORIGINS", "")
	t.Setenv("JANUSLY_WEB_BASE_URL", "https://App.Janusly.Example:443/path")
	if !isAllowedRequestOrigin("https://app.janusly.example") {
		t.Fatal("JANUSLY_WEB_BASE_URL origin must be normalized and allowed for same-origin session requests")
	}
	if isAllowedRequestOrigin("https://attacker.example") {
		t.Fatal("unrelated origin must stay refused")
	}
	for _, local := range []string{"http://localhost:5173", "http://127.0.0.1:5174"} {
		if isAllowedRequestOrigin(local) {
			t.Fatalf("production without API_ALLOWED_ORIGINS must refuse the dev origin %s", local)
		}
	}
	t.Setenv("JANUSLY_ENV", "development")
	if !isAllowedRequestOrigin("http://localhost:5173") {
		t.Fatal("development keeps the Vite dev origins by default")
	}
	t.Setenv("API_ALLOWED_ORIGINS", "   ")
	if !isAllowedRequestOrigin("http://localhost:5173") {
		t.Fatal("whitespace-only API_ALLOWED_ORIGINS in development keeps the Vite dev defaults")
	}
	t.Setenv("JANUSLY_ENV", "production")
	if isAllowedRequestOrigin("http://localhost:5173") {
		t.Fatal("whitespace-only API_ALLOWED_ORIGINS in production must still refuse dev origins")
	}
	t.Setenv("API_ALLOWED_ORIGINS", "")
	// Malformed or hostless JANUSLY_WEB_BASE_URL must not panic or allow empty-host origins.
	for _, bad := range []string{"://bad", "http://:8080", "https://user:pw@app.example"} {
		t.Setenv("JANUSLY_WEB_BASE_URL", bad)
		if got := webBaseOrigin(); got != "" {
			t.Fatalf("webBaseOrigin(%q) = %q, want empty", bad, got)
		}
	}
}
