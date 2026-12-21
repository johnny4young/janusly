package main

import (
	"strings"
	"testing"

	"github.com/johnny4young/janusly/internal/tokenhmac"
)

// The signer falls back to a constant that ships in the source tree when
// no dedicated secret is configured. Production and non-loopback listeners
// must refuse to START in that state unless explicitly acknowledged in dev.
func TestRequireSigningSecret(t *testing.T) {
	reset := func(t *testing.T) {
		t.Setenv("JANUSLY_RESUME_TOKEN_SECRET", "")
		t.Setenv("JANUSLY_RESUME_TOKEN_SECRET_PREVIOUS", "")
		t.Setenv("JANUSLY_ALLOW_DEV_SIGNING_SECRET", "")
	}

	t.Run("development keeps the fallback until it serves", func(t *testing.T) {
		reset(t)
		if err := requireSigningSecret(false); err != nil {
			t.Fatalf("development must keep its local fallback: %v", err)
		}
		for _, host := range []string{"127.0.0.1", "::1"} {
			if err := tokenhmac.ValidateListener(host); err != nil {
				t.Fatalf("loopback %q must keep the fallback: %v", host, err)
			}
		}
	})

	t.Run("non-loopback listener requires secret or explicit escape hatch", func(t *testing.T) {
		for _, host := range []string{"", "0.0.0.0", "::"} {
			reset(t)
			err := tokenhmac.ValidateListener(host)
			if err == nil {
				t.Fatalf("non-loopback %q without signing secret must refuse to serve", host)
			}
			if !strings.Contains(err.Error(), "JANUSLY_RESUME_TOKEN_SECRET") || !strings.Contains(err.Error(), "JANUSLY_ALLOW_DEV_SIGNING_SECRET") {
				t.Fatalf("error must name both secret and escape hatch: %v", err)
			}
			t.Setenv("JANUSLY_ALLOW_DEV_SIGNING_SECRET", "true")
			if err := tokenhmac.ValidateListener(host); err != nil {
				t.Fatalf("explicit dev escape hatch on %q must serve: %v", host, err)
			}
			t.Setenv("JANUSLY_ALLOW_DEV_SIGNING_SECRET", "")
			t.Setenv("JANUSLY_RESUME_TOKEN_SECRET", "a-real-deployment-secret")
			if err := tokenhmac.ValidateListener(host); err != nil {
				t.Fatalf("a configured secret on %q must serve: %v", host, err)
			}
		}
	})

	t.Run("production enforces secret and refuses dev escape hatch", func(t *testing.T) {
		reset(t)
		err := requireSigningSecret(true)
		if err == nil {
			t.Fatal("production without a signing secret must refuse to start")
		}
		if !strings.Contains(err.Error(), "JANUSLY_RESUME_TOKEN_SECRET") {
			t.Fatalf("the error must name the variable to set: %v", err)
		}

		t.Setenv("JANUSLY_RESUME_TOKEN_SECRET", "a-real-deployment-secret")
		if err := requireSigningSecret(true); err != nil {
			t.Fatalf("a configured production deployment must start: %v", err)
		}

		t.Setenv("JANUSLY_ALLOW_DEV_SIGNING_SECRET", "true")
		if err := requireSigningSecret(true); err == nil || !strings.Contains(err.Error(), "JANUSLY_ALLOW_DEV_SIGNING_SECRET") {
			t.Fatalf("production must refuse JANUSLY_ALLOW_DEV_SIGNING_SECRET even with a secret: %v", err)
		}

		t.Setenv("JANUSLY_ALLOW_DEV_SIGNING_SECRET", "")
		t.Setenv("JANUSLY_RESUME_TOKEN_SECRET", "   ")
		if requireSigningSecret(true) == nil {
			t.Fatal("blank secret must be rejected")
		}
	})

	t.Run("previous keys require primary secret", func(t *testing.T) {
		reset(t)
		t.Setenv("JANUSLY_RESUME_TOKEN_SECRET_PREVIOUS", "old-secret-a")
		err := requireSigningSecret(false)
		if err == nil || !strings.Contains(err.Error(), "JANUSLY_RESUME_TOKEN_SECRET_PREVIOUS") {
			t.Fatalf("previous keys without primary secret must fail: %v", err)
		}
	})
}

// The SSO development bypass also disables enforced SSO for real
// Supabase identities, so production must refuse to start with it set
// rather than run with an organization's SSO requirement silently void.
func TestRefuseDevBypassInProduction(t *testing.T) {
	t.Setenv("ALLOW_DEV_SSO_BYPASS", "true")
	if err := refuseDevBypassInProduction(false); err != nil {
		t.Fatalf("development may keep the bypass: %v", err)
	}
	err := refuseDevBypassInProduction(true)
	if err == nil {
		t.Fatal("production with the bypass set must refuse to start")
	}
	if !strings.Contains(err.Error(), "ALLOW_DEV_SSO_BYPASS") {
		t.Fatalf("the error must name the variable: %v", err)
	}
	t.Setenv("ALLOW_DEV_SSO_BYPASS", "")
	if err := refuseDevBypassInProduction(true); err != nil {
		t.Fatalf("production without the bypass must start: %v", err)
	}
}
