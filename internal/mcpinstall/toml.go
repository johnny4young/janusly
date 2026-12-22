package mcpinstall

import (
	"errors"
	"fmt"
	"reflect"
	"strconv"
	"strings"

	"github.com/BurntSushi/toml"
)

// CodexTOMLSnippet renders the canonical Codex TOML block for a server entry.
func CodexTOMLSnippet(name, mcpURL, tokenEnv string, oauth bool) string {
	var b strings.Builder
	fmt.Fprintf(&b, "[mcp_servers.%s]\n", name)
	fmt.Fprintf(&b, "url = %s\n", strconv.Quote(mcpURL))
	if !oauth {
		fmt.Fprintf(&b, "bearer_token_env_var = %s\n", strconv.Quote(tokenEnv))
	}
	return b.String()
}

type tomlRejectError struct {
	reason  string
	snippet string
}

func (e *tomlRejectError) Error() string {
	return fmt.Sprintf("%s\nSuggested Codex configuration:\n\n%s", e.reason, strings.TrimRight(e.snippet, "\n"))
}

// mergeCodexTOML uses parse-edit-verify against BurntSushi/toml so unrelated
// tables, comments, and user tool policies (disabled_tools, approval_mode,
// [mcp_servers.<name>.tools.*]) are never dropped or duplicated.
func mergeCodexTOML(existing []byte, name, mcpURL, tokenEnv string, oauth bool) ([]byte, error) {
	snippet := CodexTOMLSnippet(name, mcpURL, tokenEnv, oauth)
	text := string(existing)
	eol := "\n"
	if strings.Contains(text, "\r\n") {
		eol = "\r\n"
	}

	if strings.TrimSpace(text) == "" {
		out := strings.ReplaceAll(snippet, "\n", eol)
		var parsed map[string]any
		if _, err := toml.Decode(out, &parsed); err != nil {
			return nil, fmt.Errorf("rendered Codex TOML failed verification: %w", err)
		}
		return []byte(out), nil
	}

	// Step 1: Parse existing document with a real TOML parser.
	var before map[string]any
	if _, err := toml.Decode(text, &before); err != nil {
		return nil, &tomlRejectError{
			reason:  fmt.Sprintf("existing Codex TOML is invalid at %s; refusing to modify", tomlErrorLine(err)),
			snippet: snippet,
		}
	}

	hasServerEntry, err := inspectCodexEntry(before, name)
	if err != nil {
		return nil, &tomlRejectError{reason: err.Error(), snippet: snippet}
	}

	// Check for conflicting auth subtable [mcp_servers.<name>.auth].
	if hasServerEntry {
		servers := before["mcp_servers"].(map[string]any)
		entry := servers[name].(map[string]any)
		if _, ok := entry["command"]; ok {
			return nil, &tomlRejectError{reason: stdioEntryConflict(name), snippet: snippet}
		}
		if authVal, ok := entry["auth"]; ok {
			if _, isTable := authVal.(map[string]any); isTable {
				return nil, &tomlRejectError{
					reason:  fmt.Sprintf("existing [mcp_servers.%s.auth] table conflicts with installer-managed credentials; update manually", name),
					snippet: snippet,
				}
			}
		}
	}

	// Step 2: Edit only installer-owned fields in canonical table, or append if absent.
	norm := strings.ReplaceAll(text, "\r\n", "\n")
	canonicalHeader := "[mcp_servers." + name + "]"
	canonicalHeaders := findCanonicalTableHeaders(norm, canonicalHeader)

	var candidate string
	if !hasServerEntry {
		if len(canonicalHeaders) > 0 {
			return nil, &tomlRejectError{
				reason:  fmt.Sprintf("ambiguous header %s found in Codex TOML; refusing to modify", canonicalHeader),
				snippet: snippet,
			}
		}
		candidate = appendCodexSection(norm, snippet)
	} else {
		if len(canonicalHeaders) != 1 {
			return nil, &tomlRejectError{
				reason: fmt.Sprintf(
					"existing mcp_servers.%s entry uses inline, dotted, quoted, spaced, or duplicate TOML syntax that cannot be edited safely in place",
					name,
				),
				snippet: snippet,
			}
		}
		edited, err := editCodexSection(norm, name, mcpURL, tokenEnv, oauth, snippet)
		if err != nil {
			return nil, err
		}
		candidate = edited
	}

	// Step 3: Re-parse candidate and assert deep structural equality for everything
	// outside the installer-owned fields of mcp_servers.<name>.
	var after map[string]any
	if _, err := toml.Decode(candidate, &after); err != nil {
		return nil, &tomlRejectError{
			reason:  fmt.Sprintf("edited Codex TOML failed verification at %s; refusing to write", tomlErrorLine(err)),
			snippet: snippet,
		}
	}

	expected := computeExpectedCodexTree(before, name, mcpURL, tokenEnv, oauth)
	if !reflect.DeepEqual(after, expected) {
		return nil, &tomlRejectError{
			reason:  fmt.Sprintf("edited Codex TOML did not match expected structure for mcp_servers.%s; refusing to write", name),
			snippet: snippet,
		}
	}

	return []byte(strings.ReplaceAll(candidate, "\n", eol)), nil
}

// tomlErrorLine locates a parse error without quoting config text, which may
// hold secrets.
func tomlErrorLine(err error) string {
	if perr, ok := errors.AsType[toml.ParseError](err); ok {
		return fmt.Sprintf("line %d", perr.Position.Line)
	}
	return "an unknown line"
}

func inspectCodexEntry(root map[string]any, name string) (bool, error) {
	rawServers, ok := root["mcp_servers"]
	if !ok {
		return false, nil
	}
	servers, ok := rawServers.(map[string]any)
	if !ok {
		return false, fmt.Errorf(`"mcp_servers" in Codex TOML is not a table`)
	}
	rawEntry, ok := servers[name]
	if !ok {
		return false, nil
	}
	if _, ok := rawEntry.(map[string]any); !ok {
		return false, fmt.Errorf(`"mcp_servers.%s" in Codex TOML is not a table`, name)
	}
	return true, nil
}

// findCanonicalTableHeaders returns line indices whose trimmed code portion
// equals exactHeader (e.g. "[mcp_servers.janusly]"), skipping multiline strings.
func findCanonicalTableHeaders(norm, exactHeader string) []int {
	lines := strings.Split(norm, "\n")
	var found []int
	inMulti := ""
	for i, line := range lines {
		if inMulti != "" {
			inMulti = advanceMultiline(line, inMulti)
			continue
		}
		code := stripTOMLComment(line)
		trimmed := strings.TrimSpace(code)
		if trimmed == exactHeader {
			found = append(found, i)
		}
		inMulti = startMultiline(line)
	}
	return found
}

func appendCodexSection(norm, snippet string) string {
	trimmedRight := strings.TrimRight(norm, "\n")
	if trimmedRight == "" {
		return snippet
	}
	return trimmedRight + "\n\n" + snippet
}

func editCodexSection(norm, name, mcpURL, tokenEnv string, oauth bool, snippet string) (string, error) {
	hasTrailingNewline := strings.HasSuffix(norm, "\n")
	lines := strings.Split(strings.TrimSuffix(norm, "\n"), "\n")

	targetHeader := "[mcp_servers." + name + "]"
	httpHeadersHeader := "[mcp_servers." + name + ".http_headers]"
	envHTTPHeadersHeader := "[mcp_servers." + name + ".env_http_headers]"

	blocks := parseAllTableBlocks(lines)
	targetIdx := -1
	for i, b := range blocks {
		if b.header == targetHeader {
			targetIdx = i
			break
		}
	}
	if targetIdx < 0 {
		return "", &tomlRejectError{
			reason:  fmt.Sprintf("could not locate canonical header %s", targetHeader),
			snippet: snippet,
		}
	}

	// Build replacement lines for every block, modifying only targetHeader and
	// Authorization inside its http_headers / env_http_headers subtables.
	out := make([]string, 0, len(lines)+4)
	cursor := 0
	for _, blk := range blocks {
		if blk.start > cursor {
			out = append(out, lines[cursor:blk.start]...)
		}
		blockLines := lines[blk.start:blk.end]
		switch blk.header {
		case targetHeader:
			updated, err := rewriteMainServerBlock(blockLines, mcpURL, tokenEnv, oauth, snippet)
			if err != nil {
				return "", err
			}
			out = append(out, updated...)
		case httpHeadersHeader, envHTTPHeadersHeader:
			updated, err := stripAuthFromHeaderSubtable(blockLines, snippet)
			if err != nil {
				return "", err
			}
			out = append(out, updated...)
		default:
			out = append(out, blockLines...)
		}
		cursor = blk.end
	}
	if cursor < len(lines) {
		out = append(out, lines[cursor:]...)
	}

	result := strings.Join(out, "\n")
	if hasTrailingNewline {
		result += "\n"
	}
	return result, nil
}

type parsedBlock struct {
	header string
	start  int
	end    int
}

func parseAllTableBlocks(lines []string) []parsedBlock {
	var blocks []parsedBlock
	inMulti := ""
	for i, line := range lines {
		if inMulti != "" {
			inMulti = advanceMultiline(line, inMulti)
			continue
		}
		trimmed := strings.TrimSpace(stripTOMLComment(line))
		if isAnyTableHeader(trimmed) {
			if len(blocks) > 0 {
				blocks[len(blocks)-1].end = i
			}
			blocks = append(blocks, parsedBlock{header: trimmed, start: i, end: len(lines)})
		}
		inMulti = startMultiline(line)
	}
	return blocks
}

func isAnyTableHeader(trimmed string) bool {
	return len(trimmed) >= 2 && trimmed[0] == '[' && trimmed[len(trimmed)-1] == ']'
}

func rewriteMainServerBlock(blockLines []string, mcpURL, tokenEnv string, oauth bool, snippet string) ([]string, error) {
	urlLine := "url = " + strconv.Quote(mcpURL)
	bearerLine := "bearer_token_env_var = " + strconv.Quote(tokenEnv)

	out := make([]string, 0, len(blockLines)+2)
	out = append(out, blockLines[0]) // keep header line verbatim

	urlSet := false
	bearerSet := false
	urlOutIdx := -1
	inMulti := ""

	for i := 1; i < len(blockLines); i++ {
		line := blockLines[i]
		if inMulti != "" {
			out = append(out, line)
			inMulti = advanceMultiline(line, inMulti)
			continue
		}
		code := stripTOMLComment(line)
		key, val, ok := splitTOMLKeyVal(code)
		if !ok {
			out = append(out, line)
			inMulti = startMultiline(line)
			continue
		}

		nextMulti := startMultiline(line)
		switch key {
		case "url":
			if nextMulti != "" {
				return nil, &tomlRejectError{reason: "multiline url value cannot be edited safely in place", snippet: snippet}
			}
			if !urlSet {
				urlOutIdx = len(out)
				out = append(out, urlLine)
				urlSet = true
			}
		case "bearer_token_env_var":
			if nextMulti != "" {
				return nil, &tomlRejectError{reason: "multiline bearer_token_env_var value cannot be edited safely in place", snippet: snippet}
			}
			if !oauth && !bearerSet {
				out = append(out, bearerLine)
				bearerSet = true
			}
		case "http_headers_helper", "auth":
			if nextMulti != "" {
				return nil, &tomlRejectError{reason: fmt.Sprintf("multiline %s value cannot be edited safely in place", key), snippet: snippet}
			}
			// Drop conflicting credential keys owned by the installer.
		case "http_headers", "env_http_headers":
			if nextMulti != "" {
				return nil, &tomlRejectError{reason: fmt.Sprintf("multiline %s value cannot be edited safely in place", key), snippet: snippet}
			}
			rewritten, keep, err := stripAuthFromInlineHeaderTable(key, val, snippet)
			if err != nil {
				return nil, err
			}
			if keep {
				out = append(out, rewritten)
			}
		default:
			if strings.HasPrefix(key, "http_headers.") || strings.HasPrefix(key, "env_http_headers.") {
				parts := strings.SplitN(key, ".", 2)
				if len(parts) == 2 && strings.EqualFold(unquoteTOMLKey(parts[1]), "Authorization") {
					if nextMulti != "" {
						return nil, &tomlRejectError{reason: fmt.Sprintf("multiline %s value cannot be edited safely in place", key), snippet: snippet}
					}
					continue
				}
			}
			out = append(out, line)
			inMulti = nextMulti
		}
	}

	// Preserve trailing blank lines at the end of the section when inserting missing keys.
	insertAt := len(out)
	for insertAt > 1 && strings.TrimSpace(out[insertAt-1]) == "" {
		insertAt--
	}

	if !urlSet {
		out = insertLine(out, insertAt, urlLine)
		urlOutIdx = insertAt
		insertAt++
	}
	if !oauth && !bearerSet {
		pos := insertAt
		if urlOutIdx >= 0 && urlOutIdx+1 <= insertAt {
			pos = urlOutIdx + 1
		}
		out = insertLine(out, pos, bearerLine)
	}

	return out, nil
}

func stripAuthFromHeaderSubtable(blockLines []string, snippet string) ([]string, error) {
	out := make([]string, 0, len(blockLines))
	out = append(out, blockLines[0])
	inMulti := ""
	hasNonBlankBody := false
	for i := 1; i < len(blockLines); i++ {
		line := blockLines[i]
		if inMulti != "" {
			out = append(out, line)
			hasNonBlankBody = true
			inMulti = advanceMultiline(line, inMulti)
			continue
		}
		code := stripTOMLComment(line)
		key, _, ok := splitTOMLKeyVal(code)
		if ok && strings.EqualFold(unquoteTOMLKey(key), "Authorization") {
			if startMultiline(line) != "" {
				return nil, &tomlRejectError{reason: "multiline Authorization header cannot be edited safely in place", snippet: snippet}
			}
			continue
		}
		if strings.TrimSpace(code) != "" {
			hasNonBlankBody = true
		}
		out = append(out, line)
		inMulti = startMultiline(line)
	}
	// If the subtable now has no keys left, drop the empty subtable header too
	// (preserving trailing blank lines) so structural equality matches.
	if !hasNonBlankBody {
		var blanks []string
		for i := 1; i < len(out); i++ {
			if strings.TrimSpace(out[i]) == "" {
				blanks = append(blanks, out[i])
			} else {
				// Comments remain inside the subtable, so keep header.
				return out, nil
			}
		}
		return blanks, nil
	}
	return out, nil
}

func stripAuthFromInlineHeaderTable(key, val, snippet string) (string, bool, error) {
	trimmed := strings.TrimSpace(val)
	if !strings.HasPrefix(trimmed, "{") || !strings.HasSuffix(trimmed, "}") {
		return "", false, &tomlRejectError{
			reason:  fmt.Sprintf("%s uses non-inline syntax that cannot be edited safely in place", key),
			snippet: snippet,
		}
	}
	inner := strings.TrimSpace(trimmed[1 : len(trimmed)-1])
	if inner == "" {
		return key + " = {}", true, nil
	}
	entries, err := splitInlineTableEntries(inner)
	if err != nil {
		return "", false, &tomlRejectError{
			reason:  fmt.Sprintf("could not parse %s inline table: %v", key, err),
			snippet: snippet,
		}
	}
	var kept []string
	removed := false
	for _, entry := range entries {
		k, _, ok := splitTOMLKeyVal(entry)
		if !ok {
			return "", false, &tomlRejectError{
				reason:  fmt.Sprintf("could not parse entry %q in %s", entry, key),
				snippet: snippet,
			}
		}
		if strings.EqualFold(unquoteTOMLKey(k), "Authorization") {
			removed = true
			continue
		}
		kept = append(kept, strings.TrimSpace(entry))
	}
	if !removed {
		return key + " = " + trimmed, true, nil
	}
	if len(kept) == 0 {
		return "", false, nil
	}
	return fmt.Sprintf("%s = { %s }", key, strings.Join(kept, ", ")), true, nil
}

func splitInlineTableEntries(inner string) ([]string, error) {
	var parts []string
	var cur strings.Builder
	inQuote := byte(0)
	escaped := false
	depth := 0
	for i := 0; i < len(inner); i++ {
		ch := inner[i]
		if inQuote != 0 {
			cur.WriteByte(ch)
			if inQuote == '"' && escaped {
				escaped = false
				continue
			}
			if inQuote == '"' && ch == '\\' {
				escaped = true
				continue
			}
			if ch == inQuote {
				inQuote = 0
			}
			continue
		}
		switch ch {
		case '"', '\'':
			inQuote = ch
			cur.WriteByte(ch)
		case '{', '[':
			depth++
			cur.WriteByte(ch)
		case '}', ']':
			depth--
			cur.WriteByte(ch)
		case ',':
			if depth == 0 {
				parts = append(parts, strings.TrimSpace(cur.String()))
				cur.Reset()
				continue
			}
			cur.WriteByte(ch)
		default:
			cur.WriteByte(ch)
		}
	}
	if inQuote != 0 || depth != 0 {
		return nil, fmt.Errorf("unterminated inline table")
	}
	if rest := strings.TrimSpace(cur.String()); rest != "" {
		parts = append(parts, rest)
	}
	return parts, nil
}

func computeExpectedCodexTree(before map[string]any, name, mcpURL, tokenEnv string, oauth bool) map[string]any {
	cloned := deepCloneMap(before)
	servers, ok := cloned["mcp_servers"].(map[string]any)
	if !ok {
		servers = map[string]any{}
		cloned["mcp_servers"] = servers
	}
	entry, ok := servers[name].(map[string]any)
	if !ok {
		entry = map[string]any{}
		servers[name] = entry
	}
	entry["url"] = mcpURL
	if oauth {
		delete(entry, "bearer_token_env_var")
	} else {
		entry["bearer_token_env_var"] = tokenEnv
	}
	delete(entry, "http_headers_helper")
	delete(entry, "auth")
	for _, hdrKey := range []string{"http_headers", "env_http_headers"} {
		if hdrMap, ok := entry[hdrKey].(map[string]any); ok {
			removed := false
			for k := range hdrMap {
				if strings.EqualFold(k, "Authorization") {
					delete(hdrMap, k)
					removed = true
				}
			}
			if removed && len(hdrMap) == 0 {
				delete(entry, hdrKey)
			}
		}
	}
	return cloned
}

func deepCloneMap(in map[string]any) map[string]any {
	out := make(map[string]any, len(in))
	for k, v := range in {
		out[k] = deepCloneVal(v)
	}
	return out
}

func deepCloneVal(v any) any {
	switch x := v.(type) {
	case map[string]any:
		return deepCloneMap(x)
	case []any:
		cp := make([]any, len(x))
		for i, elem := range x {
			cp[i] = deepCloneVal(elem)
		}
		return cp
	case []map[string]any:
		cp := make([]map[string]any, len(x))
		for i, elem := range x {
			cp[i] = deepCloneMap(elem)
		}
		return cp
	default:
		return v
	}
}

func insertLine(lines []string, idx int, line string) []string {
	out := make([]string, 0, len(lines)+1)
	out = append(out, lines[:idx]...)
	out = append(out, line)
	out = append(out, lines[idx:]...)
	return out
}

func splitTOMLKeyVal(code string) (string, string, bool) {
	inQuote := byte(0)
	escaped := false
	for i := 0; i < len(code); i++ {
		ch := code[i]
		if inQuote != 0 {
			if inQuote == '"' && escaped {
				escaped = false
				continue
			}
			if inQuote == '"' && ch == '\\' {
				escaped = true
				continue
			}
			if ch == inQuote {
				inQuote = 0
			}
			continue
		}
		if ch == '"' || ch == '\'' {
			inQuote = ch
			continue
		}
		if ch == '=' {
			return strings.TrimSpace(code[:i]), strings.TrimSpace(code[i+1:]), true
		}
	}
	return "", "", false
}

func unquoteTOMLKey(key string) string {
	key = strings.TrimSpace(key)
	if len(key) >= 2 && ((key[0] == '"' && key[len(key)-1] == '"') || (key[0] == '\'' && key[len(key)-1] == '\'')) {
		return key[1 : len(key)-1]
	}
	return key
}

func stripTOMLComment(line string) string {
	inQuote := byte(0)
	escaped := false
	for i := 0; i < len(line); i++ {
		ch := line[i]
		if inQuote != 0 {
			if inQuote == '"' && escaped {
				escaped = false
				continue
			}
			if inQuote == '"' && ch == '\\' {
				escaped = true
				continue
			}
			if ch == inQuote {
				inQuote = 0
			}
			continue
		}
		if ch == '"' || ch == '\'' {
			inQuote = ch
			continue
		}
		if ch == '#' {
			return line[:i]
		}
	}
	return line
}

func startMultiline(line string) string {
	return scanMultilineState(line, "")
}

func advanceMultiline(line, delim string) string {
	return scanMultilineState(line, delim)
}

func scanMultilineState(line, state string) string {
	for i := 0; i < len(line); {
		if state != "" {
			if state == `"""` && line[i] == '\\' && i+1 < len(line) {
				i += 2
				continue
			}
			if strings.HasPrefix(line[i:], state) {
				i += 3
				state = ""
				continue
			}
			i++
			continue
		}
		if line[i] == '#' {
			break
		}
		if strings.HasPrefix(line[i:], `"""`) {
			state = `"""`
			i += 3
			continue
		}
		if strings.HasPrefix(line[i:], `'''`) {
			state = `'''`
			i += 3
			continue
		}
		if line[i] == '"' || line[i] == '\'' {
			q := line[i]
			i++
			for i < len(line) {
				if q == '"' && line[i] == '\\' && i+1 < len(line) {
					i += 2
					continue
				}
				if line[i] == q {
					i++
					break
				}
				i++
			}
			continue
		}
		i++
	}
	return state
}
