// Retry-policy evaluation, implements the contract's pure evaluator
// (core/retry-policy.ts): a serialized error maps to label strings (HTTP
// status, status family, name/code, synthetic timeout/network), the node's
// declared policy decides whether to retry, and the delay supports
// exponential backoff, a hard cap, and full jitter in [delay/2, delay].
package engine

import (
	"errors"
	"math"
	"regexp"
	"strconv"
	"strings"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/signature"
)

// ExecError is the structured executor error — the Go shape of the
// contract's SerializedError. Executors that know their failure's identity
// (HTTP status, timeout code) return one; plain errors carry message only.
type ExecError struct {
	Message    string
	Name       string
	Code       string
	StatusCode int
	Details    any
	// WriteSide marks an error raised AFTER external effects may have
	// happened (error.writeSide) — the retry ladder
	// must not whole-node retry it; operator-gated replay is safer than
	// duplicate external effects.
	WriteSide bool
}

func (e *ExecError) Error() string { return e.Message }

// ErrorDetails lets wrapped executor diagnostics survive the retry and
// terminal-failure lifecycle without coupling the engine to executor types.
func (e *ExecError) ErrorDetails() any { return e.Details }

// richError is the identity contract structured domain/executor errors
// satisfy so classification survives both redaction and persistence.
type richError interface {
	error
	ErrorName() string
	ErrorCode() string
	ErrorStatusCode() int
}

type detailedError interface {
	ErrorDetails() any
}

// serializeError projects any error into the persisted error_json shape.
func serializeError(err error) map[string]any {
	if exec, ok := errors.AsType[*ExecError](err); ok {
		out := map[string]any{"message": exec.Message, "name": "Error"}
		if exec.Name != "" {
			out["name"] = exec.Name
		}
		if exec.Code != "" {
			out["code"] = exec.Code
		}
		if exec.StatusCode != 0 {
			out["statusCode"] = exec.StatusCode
		}
		if exec.Details != nil {
			out["details"] = exec.Details
		}
		if exec.WriteSide {
			out["writeSide"] = true
		}
		return out
	}
	if rich, ok := errors.AsType[richError](err); ok {
		out := map[string]any{"message": rich.Error(), "name": rich.ErrorName()}
		if code := rich.ErrorCode(); code != "" {
			out["code"] = code
		}
		if statusCode := rich.ErrorStatusCode(); statusCode != 0 {
			out["statusCode"] = statusCode
		}
		var detailed detailedError
		if errors.As(err, &detailed) && detailed.ErrorDetails() != nil {
			out["details"] = detailed.ErrorDetails()
		}
		return out
	}
	// The contract wire always carries a name (every JS Error has one);
	// Go-side plain errors serialize as the base class.
	return map[string]any{"message": err.Error(), "name": "Error"}
}

// RetryPolicy remains a package-local alias for callers and tests while the
// domain package owns the one save-time/runtime retry grammar.
type RetryPolicy = domain.RetryPolicy

// parseRetryPolicy reads node.config.retry; nil means no policy (no retry).
func parseRetryPolicy(config map[string]any) *RetryPolicy {
	raw, present := config["retry"]
	if !present {
		return nil
	}
	policy, err := domain.ResolveRetryPolicy(raw)
	if err != nil {
		return nil
	}
	return policy
}

var httpStatusPattern = regexp.MustCompile(`^(\d)xx$`)

// classifyError converts a serialized error into pattern-matching labels:
// name, code, exact status, status family, and the synthetic timeout /
// network flags derived from message wording and well-known codes.
func classifyError(serr map[string]any) []string {
	seen := map[string]bool{}
	var labels []string
	add := func(label string) {
		if label != "" && !seen[label] {
			seen[label] = true
			labels = append(labels, label)
		}
	}
	name, _ := serr["name"].(string)
	code, _ := serr["code"].(string)
	add(name)
	add(code)
	if status, ok := serr["statusCode"].(int); ok && status != 0 {
		add(strconv.Itoa(status))
		add(strconv.Itoa(status/100) + "xx")
	}
	message, _ := serr["message"].(string)
	lower := strings.ToLower(message)
	if strings.Contains(lower, "timeout") || strings.Contains(lower, "timed out") ||
		signature.IsTimeoutFailure(message) || signature.IsTimeoutFailure(code) || code == "NODE_TIMEOUT" {
		add("timeout")
	}
	// A status means the peer answered, so message wording cannot prove a transport fault.
	status, _ := serr["statusCode"].(int)
	messageNetwork := status == 0 && (strings.Contains(lower, "network") || signature.IsNetworkFailure(message))
	if messageNetwork || signature.IsNetworkFailure(code) {
		add("network")
	}
	return labels
}

func matchesPattern(label, pattern string) bool {
	if label == pattern {
		return true
	}
	match := httpStatusPattern.FindStringSubmatch(pattern)
	if match == nil {
		return false
	}
	return strings.HasPrefix(label, match[1]) && len(label) == 3
}

// shouldRetry refuses a writeSide error, because external effects may already
// have happened, then honours ignoreOn, then retryOn (empty retryOn = retry
// everything not ignored); no policy means no retry.
func shouldRetry(serr map[string]any, policy *RetryPolicy) bool {
	// An approver's answer covers one execution; a retry would ask again.
	// Loop replay guards need operator confirmation or a fresh redrive.
	code, _ := serr["code"].(string)
	if policy == nil || serr["writeSide"] == true || serr["name"] == "ToolApprovalError" ||
		code == "LOOP_INPUTS_CHANGED" || code == "LOOP_AMBIGUOUS_ITEMS" || code == executors.LoopSupersededCode {
		return false
	}
	labels := classifyError(serr)
	matchesAny := func(patterns []string) bool {
		for _, pattern := range patterns {
			for _, label := range labels {
				if matchesPattern(label, pattern) {
					return true
				}
			}
		}
		return false
	}
	if matchesAny(policy.IgnoreOn) {
		return false
	}
	if len(policy.RetryOn) == 0 {
		return true
	}
	return matchesAny(policy.RetryOn)
}

// retryDelayMs is computeRetryDelay raised to the limiter's retry-after when
// the failure is an HTTP auth rate limit, so a retry does not land in the same
// window and burn another count.
func retryDelayMs(serr map[string]any, attempt int, policy *RetryPolicy, rand func() float64) float64 {
	delay := computeRetryDelay(attempt, policy, rand)
	if serr["code"] != "HTTP_AUTH_RATE_LIMITED" {
		return delay
	}
	details, _ := serr["details"].(map[string]any)
	var seconds float64
	switch v := details["retryAfterSec"].(type) {
	case int:
		seconds = float64(v)
	case float64:
		seconds = v
	}
	return math.Min(math.Max(delay, seconds*1000), domain.RetryMaxDelayMS)
}

// computeRetryDelay returns the next delay in milliseconds; rand supplies
// the jitter sample so tests stay deterministic.
func computeRetryDelay(attempt int, policy *RetryPolicy, rand func() float64) float64 {
	if policy == nil {
		return 0
	}
	raw := policy.DelayMs
	if policy.Backoff == "exponential" {
		raw = policy.DelayMs * math.Pow(2, float64(attempt-1))
	}
	capped := raw
	if policy.MaxDelayMs != nil {
		capped = math.Min(raw, *policy.MaxDelayMs)
	}
	capped = math.Min(capped, domain.RetryMaxDelayMS)
	if !policy.Jitter {
		return capped
	}
	min := math.Floor(capped * 0.5)
	return math.Floor(min + rand()*(capped-min))
}
