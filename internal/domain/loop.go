package domain

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
)

// LoopConfigDigest hashes the authored for_each fields that determine item
// payloads (tool, items, input), deliberately ignoring operational tuning such
// as retry, timeoutMs, concurrency, and failure budgets so non-semantic fixes
// do not trigger a false changed-inputs confirmation on redrive.
func LoopConfigDigest(config map[string]any) string {
	if config == nil {
		config = map[string]any{}
	}
	canonical := map[string]any{
		"tool":  config["tool"],
		"items": config["items"],
		"input": config["input"],
	}
	raw, err := json.Marshal(canonical)
	if err != nil {
		return ""
	}
	sum := sha256.Sum256(raw)
	return hex.EncodeToString(sum[:])
}
