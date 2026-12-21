// Package tokenhmac owns the versioned HMAC envelope shared by signed
// browser, SSO-state, and human-resume tokens. Callers retain their own
// purpose-specific payload and expiry validation.
package tokenhmac

import (
	"crypto/hmac"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strings"

	"github.com/johnny4young/janusly/internal/config"
)

const (
	version            = "v1"
	secretEnv          = "JANUSLY_RESUME_TOKEN_SECRET"
	previousSecretsEnv = "JANUSLY_RESUME_TOKEN_SECRET_PREVIOUS"
	allowDevSecretEnv  = "JANUSLY_ALLOW_DEV_SIGNING_SECRET"
	devSecret          = "janusly-dev-resume-token-secret"
)

// ErrInvalid is deliberately context-free so callers do not disclose which
// part of a signed token failed verification.
var ErrInvalid = errors.New("invalid signed token envelope")

// SignJSON serializes payload and signs the exact v1.base64url bytes with the
// active primary signing secret.
func SignJSON(payload any) (string, error) {
	raw, err := json.Marshal(payload)
	if err != nil {
		return "", err
	}
	encoded := base64.RawURLEncoding.EncodeToString(raw)
	keys, err := signingKeys()
	if err != nil {
		return "", err
	}
	signature := signPayloadWithKey(keys[0], encoded)
	return version + "." + encoded + "." + signature, nil
}

// VerifyJSON authenticates token against the active secret and any configured
// previous secrets before decoding its JSON payload into out.
func VerifyJSON(token string, out any) error {
	parts := strings.Split(token, ".")
	if len(parts) != 3 || parts[0] != version {
		return ErrInvalid
	}
	keys, err := signingKeys()
	if err != nil {
		return err
	}
	matched := false
	for _, key := range keys {
		expectedSignature := signPayloadWithKey(key, parts[1])
		if hmac.Equal([]byte(parts[2]), []byte(expectedSignature)) {
			matched = true
		}
	}
	if !matched {
		return ErrInvalid
	}
	decoded, err := base64.RawURLEncoding.DecodeString(parts[1])
	if err != nil {
		return ErrInvalid
	}
	if err := json.Unmarshal(decoded, out); err != nil {
		return ErrInvalid
	}
	return nil
}

func digestBytesWithKey(key, purpose string, data []byte) []byte {
	mac := hmac.New(sha256.New, []byte(key))
	mac.Write([]byte(purpose + "\x00"))
	mac.Write(data)
	return mac.Sum(nil)
}

// Digest keys data to this deployment's active secret, so a stored or displayed
// digest reveals nothing about low-entropy values it covers.
func Digest(purpose string, data []byte) (string, error) {
	keys, err := signingKeys()
	if err != nil {
		return "", err
	}
	return base64.RawURLEncoding.EncodeToString(digestBytesWithKey(keys[0], purpose, data)), nil
}

// VerifyDigest checks a base64url digest against the active secret and any
// configured previous secrets in constant time.
func VerifyDigest(purpose string, data []byte, stored string) (bool, error) {
	keys, err := signingKeys()
	if err != nil {
		return false, err
	}
	if stored == "" {
		return false, nil
	}
	matched := false
	for _, key := range keys {
		expected := base64.RawURLEncoding.EncodeToString(digestBytesWithKey(key, purpose, data))
		if hmac.Equal([]byte(stored), []byte(expected)) {
			matched = true
		}
	}
	return matched, nil
}

// DigestHex returns the domain-separated HMAC-SHA256 digest as lowercase hex
// using the active primary secret.
func DigestHex(purpose string, data []byte) (string, error) {
	keys, err := signingKeys()
	if err != nil {
		return "", err
	}
	return hex.EncodeToString(digestBytesWithKey(keys[0], purpose, data)), nil
}

// VerifyDigestHex checks a 64-character lowercase hex digest against the active
// secret and any configured previous secrets in constant time.
func VerifyDigestHex(purpose string, data []byte, expectedHex string) (bool, error) {
	keys, err := signingKeys()
	if err != nil {
		return false, err
	}
	if expectedHex == "" {
		return false, nil
	}
	matched := false
	for _, key := range keys {
		expected := hex.EncodeToString(digestBytesWithKey(key, purpose, data))
		if subtle.ConstantTimeCompare([]byte(expectedHex), []byte(expected)) == 1 {
			matched = true
		}
	}
	return matched, nil
}

// ValidateStartup enforces boot-time signing-secret invariants: production
// always requires a dedicated secret and refuses the dev escape hatch;
// non-loopback listeners outside production require either a secret or
// explicit JANUSLY_ALLOW_DEV_SIGNING_SECRET=true; previous keys require a
// primary secret.
func ValidateStartup(production bool, httpHost string) error {
	allowDev := DevFallbackExplicit()
	if production && allowDev {
		return fmt.Errorf("%s must not be set when JANUSLY_ENV=production", allowDevSecretEnv)
	}
	primary := strings.TrimSpace(os.Getenv(secretEnv))
	previous := parsePreviousKeys(os.Getenv(previousSecretsEnv))
	if primary == "" && len(previous) > 0 {
		return fmt.Errorf("%s cannot be set when %s is empty", previousSecretsEnv, secretEnv)
	}
	if primary == "" {
		if production {
			return fmt.Errorf("%s is required when JANUSLY_ENV=production", secretEnv)
		}
		if httpHost != "127.0.0.1" && httpHost != "::1" && !allowDev {
			return fmt.Errorf(
				"%s is required when listening on %q (set it in .env, bind JANUSLY_HTTP_HOST=127.0.0.1, or set %s=true for local development)",
				secretEnv, httpHost, allowDevSecretEnv,
			)
		}
	}
	return nil
}

// Status reports whether a primary signing secret is configured and how many
// distinct previous secrets are active for rotation verification.
func Status() (configured bool, previousCount int) {
	primary := strings.TrimSpace(os.Getenv(secretEnv))
	if primary == "" {
		return false, 0
	}
	seen := map[string]bool{primary: true}
	for _, key := range parsePreviousKeys(os.Getenv(previousSecretsEnv)) {
		if !seen[key] {
			seen[key] = true
			previousCount++
		}
	}
	return true, previousCount
}

// DevFallbackExplicit reports whether JANUSLY_ALLOW_DEV_SIGNING_SECRET=true is set.
func DevFallbackExplicit() bool {
	return os.Getenv(allowDevSecretEnv) == "true"
}

func signPayloadWithKey(key, encodedPayload string) string {
	mac := hmac.New(sha256.New, []byte(key))
	mac.Write([]byte(version + "." + encodedPayload))
	return base64.RawURLEncoding.EncodeToString(mac.Sum(nil))
}

func parsePreviousKeys(raw string) []string {
	fields := strings.FieldsFunc(raw, func(r rune) bool {
		return r == ',' || r == '\n' || r == '\r'
	})
	var out []string
	seen := make(map[string]bool, len(fields))
	for _, field := range fields {
		key := strings.TrimSpace(field)
		if key == "" || seen[key] {
			continue
		}
		seen[key] = true
		out = append(out, key)
	}
	return out
}

func signingKeys() ([]string, error) {
	primary := strings.TrimSpace(os.Getenv(secretEnv))
	previous := parsePreviousKeys(os.Getenv(previousSecretsEnv))
	if primary == "" {
		if len(previous) > 0 {
			return nil, fmt.Errorf("%s cannot be set when %s is empty", previousSecretsEnv, secretEnv)
		}
		if config.IsProduction(nil) {
			return nil, fmt.Errorf("%s is required in production", secretEnv)
		}
		return []string{devSecret}, nil
	}
	keys := make([]string, 0, 1+len(previous))
	keys = append(keys, primary)
	for _, key := range previous {
		if key != primary {
			keys = append(keys, key)
		}
	}
	return keys, nil
}
