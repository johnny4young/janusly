//go:build integration

package secretstore

import (
	"context"
	"encoding/base64"
	"fmt"
	"testing"
	"time"
)

func TestMasterKeyRotationDecryptsLegacyAndEncryptsCurrent(t *testing.T) {
	_, q := poolAndQueries(t)
	ctx := context.Background()
	org := fmt.Sprintf("org-rot-%d", time.Now().UnixNano())
	keyA := base64.StdEncoding.EncodeToString([]byte("11111111111111111111111111111111"))
	keyB := base64.StdEncoding.EncodeToString([]byte("22222222222222222222222222222222"))

	// 1. Encrypt under Key A.
	ResetForTests()
	t.Cleanup(ResetForTests)
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY", keyA)
	t.Setenv("JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS", "")
	_, _, refA, err := CreateCredentialSecretVersion(ctx, q, struct {
		ID           string
		OrgID        string
		CredentialID string
		SecretValue  string
		CreatedBy    string
	}{OrgID: org, CredentialID: "cred-a", SecretValue: "secret-under-key-a", CreatedBy: "test"})
	if err != nil {
		t.Fatalf("create under key A: %v", err)
	}

	// 2. Rotate to Key B while keeping Key A in previous keys.
	ResetForTests()
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY", keyB)
	t.Setenv("JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS", keyA)
	gotA, err := ResolveCredentialSecretRefWithError(ctx, q, org, refA)
	if err != nil || gotA != "secret-under-key-a" {
		t.Fatalf("expected legacy secret to decrypt during rotation: got=%q err=%v", gotA, err)
	}

	_, _, refB, err := CreateCredentialSecretVersion(ctx, q, struct {
		ID           string
		OrgID        string
		CredentialID string
		SecretValue  string
		CreatedBy    string
	}{OrgID: org, CredentialID: "cred-b", SecretValue: "secret-under-key-b", CreatedBy: "test"})
	if err != nil {
		t.Fatalf("create under key B: %v", err)
	}

	// 3. Retire Key A: refB still decrypts with Key B, refA fails closed.
	ResetForTests()
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY", keyB)
	t.Setenv("JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS", "")
	gotB, err := ResolveCredentialSecretRefWithError(ctx, q, org, refB)
	if err != nil || gotB != "secret-under-key-b" {
		t.Fatalf("expected new secret to decrypt under Key B alone: got=%q err=%v", gotB, err)
	}
	gotRetired, err := ResolveCredentialSecretRefWithError(ctx, q, org, refA)
	if gotRetired != "" || err == nil {
		t.Fatalf("expected retired key secret to fail closed: got=%q err=%v", gotRetired, err)
	}
}
