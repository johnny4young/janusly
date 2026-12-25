package objectstore

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/google/uuid"
)

// identityFile holds the random id of a local store. The path alone cannot
// tell two disks apart, nor a mounted volume from its empty mount point.
const identityFile = ".janusly-store-id"

// How long a reader waits for another instance that is still writing the file.
const (
	identityReads = 10
	identityWait  = 50 * time.Millisecond
)

var linkFile = os.Link // test seam

// localLocation is "<absolute folder>#<identity>".
func localLocation(create bool) (string, error) {
	root, err := filepath.Abs(os.Getenv("JANUSLY_OBJECT_STORE_LOCAL_DIR"))
	if err != nil {
		return "", errors.New("object store root unavailable")
	}
	prefix := root + "#"
	id, err := readIdentity(root)
	if create && errors.Is(err, fs.ErrNotExist) {
		if err = createIdentity(root); err == nil {
			id, err = readIdentity(root)
		}
	}
	if err != nil {
		return prefix, fmt.Errorf("object store folder has no usable identity: %w", err)
	}
	return prefix + id, nil
}

func readIdentity(root string) (string, error) {
	for read := 1; ; read++ {
		raw, err := os.ReadFile(filepath.Join(root, identityFile))
		if err != nil {
			return "", err
		}
		id, err := uuid.Parse(strings.TrimSpace(string(raw)))
		if err == nil {
			return id.String(), nil
		}
		if read == identityReads {
			return "", fmt.Errorf("%s is empty or damaged and must be repaired: %w", identityFile, err)
		}
		time.Sleep(identityWait)
	}
}

// createIdentity never replaces an identity that another instance created
// first: files may already be recorded under it.
func createIdentity(root string) error {
	if err := os.MkdirAll(root, 0o755); err != nil {
		return err
	}
	candidate := uuid.NewString()
	temporary := filepath.Join(root, identityFile+"-"+candidate)
	if err := atomicWriteFile(temporary, []byte(candidate+"\n"), 0o644); err != nil {
		return err
	}
	defer func() { _ = os.Remove(temporary) }()
	identity := filepath.Join(root, identityFile)
	err := linkFile(temporary, identity)
	if err == nil || errors.Is(err, fs.ErrExist) {
		return nil
	}
	return writeIdentity(identity, candidate)
}

// writeIdentity is for mounted filesystems without hard links. Its file can be
// seen before it is complete, so readIdentity waits.
func writeIdentity(identity, id string) error {
	file, err := os.OpenFile(identity, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o644)
	if errors.Is(err, fs.ErrExist) {
		return nil
	}
	if err != nil {
		return err
	}
	if _, err := file.WriteString(id); err != nil {
		// Still incomplete, so no reader has accepted it.
		return errors.Join(err, file.Close(), os.Remove(identity))
	}
	return errors.Join(file.Sync(), file.Close())
}
