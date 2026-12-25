package objectstore

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func useS3(t *testing.T, endpoint string) {
	t.Helper()
	for name, value := range map[string]string{
		"JANUSLY_OBJECT_STORE_PROVIDER": "s3", "JANUSLY_OBJECT_STORE_BUCKET": "bucket",
		"JANUSLY_OBJECT_STORE_ENDPOINT": endpoint, "JANUSLY_OBJECT_STORE_REGION": "us-east-1",
		"AWS_ACCESS_KEY_ID": "test-access-key", "AWS_SECRET_ACCESS_KEY": "test-secret-key",
	} {
		t.Setenv(name, value)
	}
}

func useLocal(t *testing.T, root string) {
	t.Helper()
	t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "local")
	t.Setenv("JANUSLY_OBJECT_STORE_LOCAL_DIR", root)
}

func TestValidKeyAcceptsOnlyKeysStoredAsGiven(t *testing.T) {
	for key, want := range map[string]bool{
		"orgs/a/pdf/u/invoice.pdf": true, "orgs/a/email/e/0-a b.pdf": true,
		"": false, "/orgs/a": false, "orgs/a/": false, "orgs//a": false,
		"orgs/a/./b": false, "orgs/a/pdf/../../b/pdf/x.pdf": false,
	} {
		if got := ValidKey(key); got != want {
			t.Errorf("ValidKey(%q) = %v", key, got)
		}
	}
}

func TestLocationNamesTheStoreWithoutCredentials(t *testing.T) {
	useLocal(t, "files")
	want, _ := filepath.Abs("files")
	if provider, location, err := Location(); err != nil || provider != "local" || location != want {
		t.Fatalf("local: %s %s %v", provider, location, err)
	}
	for endpoint, want := range map[string]string{
		"": "amazonaws.com/bucket", "https://MinIO.example:9000/": "minio.example:9000/bucket",
		"http://user:pass@minio.example": "minio.example/bucket",
	} {
		useS3(t, endpoint)
		if provider, location, err := Location(); err != nil || provider != "s3" || location != want {
			t.Errorf("endpoint %q: %s %s %v", endpoint, provider, location, err)
		}
	}
	useS3(t, "minio-without-a-scheme")
	if _, location, err := Location(); err == nil {
		t.Errorf("an endpoint that does not parse has no location, got %q", location)
	}
	t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "noop")
	if _, _, err := Location(); err == nil {
		t.Error("an unconfigured store has no location")
	}
}

func TestLocalDelete(t *testing.T) {
	root, outside := t.TempDir(), t.TempDir()
	useLocal(t, root)
	write := func(path string) string {
		t.Helper()
		if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte("x"), 0o644); err != nil {
			t.Fatal(err)
		}
		return path
	}
	file := write(filepath.Join(root, "orgs/a/pdf/u/x.pdf"))
	sibling := write(filepath.Join(root, "orgs/b/pdf/x.pdf"))
	target := write(filepath.Join(outside, "x.pdf"))
	for link, to := range map[string]string{"escape": outside, "link.pdf": target} {
		if err := os.Symlink(to, filepath.Join(root, link)); err != nil {
			t.Fatal(err)
		}
	}
	for _, test := range []struct {
		name, key string
		ok        bool
	}{
		{"existing file", "orgs/a/pdf/u/x.pdf", true},
		{"file already gone", "orgs/a/pdf/u/x.pdf", true},
		{"folder already gone", "orgs/a/pdf/missing/x.pdf", true},
		{"directory", "orgs/a/pdf/u", false},
		{"key that normalizes to another tenant", "orgs/a/pdf/../../b/pdf/x.pdf", false},
		{"symlinked folder outside the root", "escape/x.pdf", false},
		{"symlink removes the link only", "link.pdf", true},
	} {
		if result := Delete(t.Context(), test.key); result.Ok != test.ok || result.Provider != "local" {
			t.Errorf("%s: %+v", test.name, result)
		}
	}
	if _, err := os.Stat(file); !os.IsNotExist(err) {
		t.Errorf("the file is still there: %v", err)
	}
	for _, kept := range []string{sibling, target, filepath.Join(root, "orgs/a/pdf/u")} {
		if _, err := os.Stat(kept); err != nil {
			t.Errorf("must be kept: %v", err)
		}
	}

	// An unmounted volume must not read as "every file is gone".
	useLocal(t, filepath.Join(root, "unmounted"))
	if result := Delete(t.Context(), "orgs/a/pdf/u/x.pdf"); result.Ok {
		t.Errorf("missing root: %+v", result)
	}
	t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "noop")
	if result := Delete(t.Context(), "orgs/a/pdf/u/x.pdf"); result.Ok {
		t.Errorf("noop: %+v", result)
	}
}

// Names that are special in a URL must reach the same key on every call.
func TestS3DeleteRemovesExactlyWhatPutStored(t *testing.T) {
	objects := map[string]bool{}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		headers := map[string]string{"host": r.Host, "content-type": r.Header.Get("Content-Type"),
			"x-amz-date": r.Header.Get("X-Amz-Date"), "x-amz-content-sha256": r.Header.Get("X-Amz-Content-Sha256")}
		signed := []string{"host", "x-amz-content-sha256", "x-amz-date"}
		if headers["content-type"] != "" {
			signed = append(signed, "content-type")
		}
		at, _ := time.Parse("20060102T150405Z", headers["x-amz-date"])
		signature, _ := signV4(r.Method, r.URL.Path, url.Values{}, headers, signed,
			headers["x-amz-content-sha256"], "test-secret-key", "us-east-1", at)
		if r.URL.RawQuery != "" || !strings.HasSuffix(r.Header.Get("Authorization"), "Signature="+signature) {
			w.WriteHeader(http.StatusForbidden)
			return
		}
		if r.Method == http.MethodPut {
			objects[r.URL.Path] = true
			return
		}
		delete(objects, r.URL.Path)
		w.WriteHeader(http.StatusNoContent)
	}))
	defer server.Close()
	useS3(t, server.URL)
	for _, name := range []string{"plain.pdf", "two words.pdf", "what?.pdf", "100%.pdf", "50%25.pdf", "a#b+c.pdf", "año.pdf"} {
		key := "orgs/a/pdf/u/" + name
		if result := Put(t.Context(), "", key, []byte("x"), "application/pdf"); !result.Ok || !objects["/bucket/"+key] {
			t.Errorf("put %q: %+v %v", name, result, objects)
		}
		if result := Delete(t.Context(), key); !result.Ok || len(objects) != 0 {
			t.Errorf("delete %q: %+v %v", name, result, objects)
		}
	}
}

func TestS3DeleteOutcomes(t *testing.T) {
	const key = "orgs/a/email/e/0-secret-name.pdf"
	body := func(code string) string {
		return fmt.Sprintf("<Error><Code>%s</Code><Key>%s</Key></Error>", code, key)
	}
	for _, test := range []struct {
		name, body, wantError string
		status                int
	}{
		{"deleted", "", "", 204},
		{"missing object", body("NoSuchKey"), "", 404},
		{"missing bucket", body("NoSuchBucket"), "status 404: NoSuchBucket", 404},
		{"404 from something else", "not found: " + key, "status 404: no error code", 404},
		{"no permission", body("AccessDenied"), "status 403: AccessDenied", 403},
		{"store failing", key, "status 503: no error code", 503},
		{"redirect", "", "status 307: no error code", 307},
	} {
		t.Run(test.name, func(t *testing.T) {
			requests := 0
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				requests++
				w.Header().Set("Location", "/elsewhere")
				w.WriteHeader(test.status)
				if test.status != http.StatusNoContent {
					_, _ = w.Write([]byte(test.body))
				}
			}))
			defer server.Close()
			useS3(t, server.URL)
			result := Delete(t.Context(), key)
			if result.Ok != (test.wantError == "") || !strings.Contains(result.Error, test.wantError) ||
				strings.Contains(result.Error, "secret-name") || requests != 1 {
				t.Fatalf("%+v after %d requests", result, requests)
			}
		})
	}

	hang := make(chan struct{})
	hanging := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { <-hang }))
	defer hanging.Close()
	defer close(hang)
	useS3(t, hanging.URL)
	ctx, cancel := context.WithTimeout(t.Context(), 50*time.Millisecond)
	defer cancel()
	if result := Delete(ctx, key); result.Error != "s3 delete failed: timeout" {
		t.Errorf("hanging store: %+v", result)
	}
	refused := httptest.NewServer(nil)
	refused.Close()
	useS3(t, refused.URL)
	if result := Delete(t.Context(), key); result.Error != "s3 delete failed: connection failed" {
		t.Errorf("refused connection: %+v", result)
	}
}
