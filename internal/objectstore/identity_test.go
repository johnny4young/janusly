package objectstore

import (
	"os"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"
)

func prepare(t *testing.T) string {
	t.Helper()
	_, location, err := PrepareLocation()
	if err != nil {
		t.Fatal(err)
	}
	return location
}

func TestALocalStoreGetsItsIdentityOnFirstUse(t *testing.T) {
	root := filepath.Join(t.TempDir(), "volume", "files")
	useLocal(t, root)
	if _, location, err := Location(); err == nil || location != root+"#" {
		t.Fatalf("a folder that was never used: %q %v", location, err)
	}
	if _, err := os.Stat(root); !os.IsNotExist(err) {
		t.Fatalf("reading the location must not create the folder: %v", err)
	}
	created := prepare(t)
	if !strings.HasPrefix(created, root+"#") || len(created) != len(root)+37 {
		t.Fatalf("location %q", created)
	}
	if _, location, err := Location(); err != nil || location != created || prepare(t) != created {
		t.Errorf("the identity must last: %q %v", location, err)
	}

	existing := t.TempDir()
	useLocal(t, existing)
	if result := Put(t.Context(), "", "orgs/a/sheets/x.csv", []byte("x"), ""); !result.Ok {
		t.Fatal(result)
	}
	if _, _, err := Location(); err == nil {
		t.Error("a folder with files but no identity proves nothing")
	}
	if other := prepare(t); other == created {
		t.Error("two folders share an identity")
	}
	if entries, _ := os.ReadDir(existing); len(entries) != 2 {
		t.Errorf("temporary files left behind: %v", entries)
	}
}

func TestInstancesAgreeOnTheIdentityOfANewStore(t *testing.T) {
	agree := func(t *testing.T) {
		useLocal(t, filepath.Join(t.TempDir(), "files"))
		locations := make([]string, 32)
		var wg sync.WaitGroup
		for i := range locations {
			wg.Go(func() { _, locations[i], _ = PrepareLocation() })
		}
		wg.Wait()
		want := prepare(t)
		for _, location := range locations {
			if location != want {
				t.Fatalf("%q, but the store is %q", location, want)
			}
		}
	}
	t.Run("hard links", agree)
	t.Run("no hard links", func(t *testing.T) {
		withoutHardLinks(t)
		for range 20 {
			agree(t)
		}
	})
}

func withoutHardLinks(t *testing.T) {
	t.Helper()
	original := linkFile
	linkFile = func(string, string) error { return syscall.ENOTSUP }
	t.Cleanup(func() { linkFile = original })
}

func TestAReaderWaitsForAnIdentityThatIsBeingWritten(t *testing.T) {
	const id = "7d0c1f0e-3f0a-4a53-9b1f-0c8f6f1b2a11"
	withoutHardLinks(t)
	root := t.TempDir()
	useLocal(t, root)
	file, err := os.Create(filepath.Join(root, identityFile))
	if err != nil {
		t.Fatal(err)
	}
	filled := make(chan error, 1)
	go func() {
		time.Sleep(identityWait)
		_, first := file.WriteString(id[:20])
		time.Sleep(identityWait)
		_, rest := file.WriteString(id[20:])
		_ = file.Close()
		if first == nil {
			first = rest
		}
		filled <- first
	}()
	if location := prepare(t); location != root+"#"+id {
		t.Errorf("location %q", location)
	}
	if err := <-filled; err != nil {
		t.Fatal(err)
	}
}

func TestAnUnusableIdentityIsNeverReplaced(t *testing.T) {
	root := t.TempDir()
	useLocal(t, root)
	// The empty file is also what a writer that died before filling it leaves.
	for _, content := range []string{"", "damaged"} {
		if err := os.WriteFile(filepath.Join(root, identityFile), []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
		if _, _, err := PrepareLocation(); err == nil || !strings.Contains(err.Error(), identityFile+" is empty or damaged") {
			t.Errorf("identity %q: %v", content, err)
		}
		if raw, _ := os.ReadFile(filepath.Join(root, identityFile)); string(raw) != content {
			t.Errorf("identity %q was replaced: %q", content, raw)
		}
	}

	if os.Geteuid() == 0 {
		return // root writes to read-only folders
	}
	readOnly := t.TempDir()
	if err := os.Chmod(readOnly, 0o555); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chmod(readOnly, 0o755) })
	useLocal(t, readOnly)
	if _, _, err := PrepareLocation(); err == nil {
		t.Error("a read-only folder cannot get an identity")
	}
}

// A missing file counts as deleted only in the folder it was written to.
func TestLocalDeleteTrustsOnlyTheStoreOfTheFile(t *testing.T) {
	const key = "orgs/a/pdf/u/x.pdf"
	mount := filepath.Join(t.TempDir(), "data")
	root := filepath.Join(mount, "files")
	useLocal(t, root)
	location := prepare(t)
	if result := Put(t.Context(), "", key, []byte("x"), ""); !result.Ok {
		t.Fatal(result)
	}
	refused := func(name string) {
		t.Helper()
		if result := Delete(t.Context(), location, key); result.Ok || result.Error == "" || strings.Contains(result.Error, "x.pdf") {
			t.Errorf("%s: %+v", name, result)
		}
	}

	if err := os.Rename(mount, mount+"-volume"); err != nil {
		t.Fatal(err)
	}
	refused("unmounted volume")
	if result := Put(t.Context(), "", "orgs/a/sheets/x.csv", []byte("x"), ""); !result.Ok {
		t.Fatal(result)
	}
	refused("folder that another upload created again")
	if other := prepare(t); other == location {
		t.Fatal("the new folder took the identity of the volume")
	}
	refused("another disk at the same path")

	if err := os.RemoveAll(mount); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(mount+"-volume", mount); err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{"mounted again", "file already gone"} {
		if result := Delete(t.Context(), location, key); !result.Ok {
			t.Errorf("%s: %+v", name, result)
		}
	}
}
