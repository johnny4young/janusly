package objectstore

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"

	"github.com/google/uuid"
)

// identityFile holds the random id of a local store. The path alone cannot
// tell two disks apart, nor a mounted volume from its empty mount point.
const identityFile = ".janusly-store-id"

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
	raw, err := os.ReadFile(filepath.Join(root, identityFile))
	if err != nil {
		return "", err
	}
	id, err := uuid.Parse(strings.TrimSpace(string(raw)))
	if err != nil {
		return "", fmt.Errorf("%s: %w", identityFile, err)
	}
	return id.String(), nil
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
	err := os.Link(temporary, identity)
	if err == nil || errors.Is(err, fs.ErrExist) {
		return nil
	}
	// Some mounted filesystems have no hard links.
	return os.Rename(temporary, identity)
}
