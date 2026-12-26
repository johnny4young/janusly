package secretstore

import (
	"encoding/base64"
	"errors"
	"os"
	"path/filepath"
	"sync"
	"testing"
)

func b64Key(seed string) string {
	return base64.StdEncoding.EncodeToString([]byte(seed))
}

func TestAssertCredentialRootKeyUsableValidatesPreviousKeys(t *testing.T) {
	ResetForTests()
	t.Cleanup(ResetForTests)

	keyA := b64Key("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
	keyB := b64Key("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")

	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY", "")
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY_FILE", "")
	t.Setenv("JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS", keyA)
	t.Setenv("JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS_FILE", "")
	if configured, err := AssertCredentialRootKeyUsable(); !configured || !errors.Is(err, ErrRootKeyMissing) {
		t.Fatalf("previous keys without primary must fail fast: configured=%v err=%v", configured, err)
	}

	ResetForTests()
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY", keyB)
	t.Setenv("JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS", "not-a-valid-key")
	if configured, err := AssertCredentialRootKeyUsable(); !configured || !errors.Is(err, ErrRootKeyInvalid) {
		t.Fatalf("malformed previous key must fail fast: configured=%v err=%v", configured, err)
	}

	ResetForTests()
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY", keyB)
	t.Setenv("JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS", keyA+", "+keyB)
	if configured, err := AssertCredentialRootKeyUsable(); !configured || err != nil {
		t.Fatalf("valid current + previous inline keys must succeed: configured=%v err=%v", configured, err)
	}

	ResetForTests()
	keyFile := filepath.Join(t.TempDir(), "prev.keys")
	if err := os.WriteFile(keyFile, []byte(keyA+"\n"+keyB+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY", keyB)
	t.Setenv("JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS", "")
	t.Setenv("JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS_FILE", keyFile)
	if configured, err := AssertCredentialRootKeyUsable(); !configured || err != nil {
		t.Fatalf("valid previous key file must succeed: configured=%v err=%v", configured, err)
	}
}

func TestAssertCredentialRootKeyUsableConcurrentAccess(t *testing.T) {
	ResetForTests()
	t.Cleanup(ResetForTests)

	keyA := b64Key("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
	keyB := b64Key("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY", keyB)
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY_FILE", "")
	t.Setenv("JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS", keyA)
	t.Setenv("JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS_FILE", "")

	var wg sync.WaitGroup
	errs := make(chan error, 16)
	for range 16 {
		wg.Go(func() {
			configured, err := AssertCredentialRootKeyUsable()
			if !configured || err != nil {
				errs <- err
			}
		})
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		t.Fatalf("concurrent root key check failed: %v", err)
	}
}
