package mcpinstall

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"strings"
)

type jsonClientKind int

const (
	jsonClientClaudeCode jsonClientKind = iota
	jsonClientCursor
)

// mergeJSONConfig performs a semantic merge into mcpServers.<name>, preserving
// unrelated top-level keys, sibling MCP servers, and non-owned fields/headers
// inside the target entry.
func mergeJSONConfig(existing []byte, kind jsonClientKind, name, mcpURL, tokenEnv string, oauth bool) ([]byte, error) {
	root := map[string]json.RawMessage{}
	trimmed := bytes.TrimSpace(existing)
	if len(trimmed) > 0 {
		if err := decodeJSONObject(trimmed, &root); err != nil {
			return nil, fmt.Errorf("existing JSON config must be an object: %w", err)
		}
	}

	servers := map[string]json.RawMessage{}
	if rawServers, ok := root["mcpServers"]; ok && !isJSONNull(rawServers) {
		if err := decodeJSONObject(rawServers, &servers); err != nil {
			return nil, fmt.Errorf(`"mcpServers" must be a JSON object: %w`, err)
		}
	}

	entry := map[string]json.RawMessage{}
	if rawEntry, ok := servers[name]; ok && !isJSONNull(rawEntry) {
		if err := decodeJSONObject(rawEntry, &entry); err != nil {
			return nil, fmt.Errorf(`"mcpServers.%s" must be a JSON object: %w`, name, err)
		}
	}
	if _, ok := entry["command"]; ok {
		return nil, errors.New(stdioEntryConflict(name))
	}

	var err error
	if kind == jsonClientClaudeCode {
		if entry["type"], err = marshalRaw("http"); err != nil {
			return nil, err
		}
	}
	if entry["url"], err = marshalRaw(mcpURL); err != nil {
		return nil, err
	}

	headers := map[string]json.RawMessage{}
	if rawHeaders, ok := entry["headers"]; ok && !isJSONNull(rawHeaders) {
		if err := decodeJSONObject(rawHeaders, &headers); err != nil {
			return nil, fmt.Errorf(`"mcpServers.%s.headers" must be a JSON object: %w`, name, err)
		}
	}
	for k := range headers {
		if strings.EqualFold(k, "Authorization") {
			delete(headers, k)
		}
	}

	if oauth {
		if len(headers) == 0 {
			delete(entry, "headers")
		} else {
			if entry["headers"], err = marshalRaw(headers); err != nil {
				return nil, err
			}
		}
	} else {
		var authVal string
		switch kind {
		case jsonClientClaudeCode:
			authVal = fmt.Sprintf("Bearer ${%s}", tokenEnv)
		case jsonClientCursor:
			authVal = fmt.Sprintf("Bearer ${env:%s}", tokenEnv)
		}
		if headers["Authorization"], err = marshalRaw(authVal); err != nil {
			return nil, err
		}
		if entry["headers"], err = marshalRaw(headers); err != nil {
			return nil, err
		}
	}

	if servers[name], err = marshalRaw(entry); err != nil {
		return nil, err
	}
	if root["mcpServers"], err = marshalRaw(servers); err != nil {
		return nil, err
	}

	return encodePrettyJSON(root)
}

// stdioEntryConflict explains why an existing stdio entry is not turned into a
// remote one: clients reject an entry that sets both command and url.
func stdioEntryConflict(name string) string {
	return fmt.Sprintf("existing %q MCP server is a stdio entry (command); remove it or pass another --name", name)
}

func decodeJSONObject(raw []byte, dst *map[string]json.RawMessage) error {
	trimmed := bytes.TrimSpace(raw)
	if len(trimmed) == 0 || trimmed[0] != '{' {
		return errors.New("expected JSON object")
	}
	dec := json.NewDecoder(bytes.NewReader(trimmed))
	if err := dec.Decode(dst); err != nil {
		return err
	}
	if err := dec.Decode(&struct{}{}); !errors.Is(err, io.EOF) {
		return errors.New("unexpected trailing tokens")
	}
	if *dst == nil {
		*dst = map[string]json.RawMessage{}
	}
	return nil
}

func isJSONNull(raw json.RawMessage) bool {
	return bytes.Equal(bytes.TrimSpace(raw), []byte("null"))
}

func marshalRaw(v any) (json.RawMessage, error) {
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	if err := enc.Encode(v); err != nil {
		return nil, err
	}
	return json.RawMessage(bytes.TrimRight(buf.Bytes(), "\n")), nil
}

func encodePrettyJSON(v any) ([]byte, error) {
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", "  ")
	if err := enc.Encode(v); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}
