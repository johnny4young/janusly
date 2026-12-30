use std::collections::HashMap;
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use crate::orgconfig::scrub_secret_shapes;
use crate::wire::format_millis_utc;

const FALLBACK_SIGNATURE_MAX_LENGTH: usize = 80;
const CLUSTER_SAMPLE_LIMIT: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureResult {
    pub signature: String,
    pub category: &'static str,
    pub suggested_owner: &'static str,
}

#[derive(Debug, Clone, Default)]
pub struct SignatureContext<'a> {
    pub node_type: &'a str,
    pub node_id: &'a str,
    pub tool_name: &'a str,
}

static SECRET_NOT_FOUND_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)secret\s+['"]?([\w\-.]+)['"]?\s+not\s+found"#).unwrap());
static ENV_MISSING_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)Missing\s+(?:env(?:ironment)?\s+)?variable[: ]+([\w\-.]+)").unwrap()
});
static CREDENTIAL_MISSING_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)credential\s+secret\s+missing\s+for\s+['"]?([\w\-.]+)['"]?"#).unwrap()
});
static MISSING_SECRET_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)Missing\s+secret[: ]+['"]?([\w\-.]+)['"]?"#).unwrap());
static HTTP_STATUS_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bHTTP\s+(\d{3})\b").unwrap());
static DNS_FAILURE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bno\s+such\s+host\b|\bserver\s+misbehaving\b|did\s+not\s+resolve\s+to\s+any\s+address|\b(?:ENOTFOUND|EAI_AGAIN)\b|getaddrinfo|name\s+resolution").unwrap()
});
static TIMEOUT_FAILURE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:timeout|timed\s+out|deadline\s+exceeded|ETIMEDOUT|UND_ERR_(?:CONNECT_TIMEOUT|HEADERS_TIMEOUT|BODY_TIMEOUT))\b").unwrap()
});
static CONNECTION_FAILURE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:ECONNRESET|ECONNREFUSED|ECONNABORTED|ENETUNREACH|EHOSTUNREACH|ENETDOWN|EPIPE|UND_ERR_SOCKET|dial\s+tcp|connection\s+(?:refused|reset)|broken\s+pipe|no\s+route\s+to\s+host|network\s+is\s+unreachable)\b|fetch\s+failed|:\s+EOF$").unwrap()
});
static PARSE_ERROR_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:invalid\s+JSON|is\s+not\s+valid\s+JSON|JSON\.parse|unexpected\s+token|unexpected\s+end\s+of\s+JSON|parse\s+error|in\s+JSON\s+at\s+position|expected\s+property\s+name)\b").unwrap()
});
static HTTP_GUARD_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:exceeds?\s+maxResponseBytes|redirect\s+limit\s+exceeded|target\s+is\s+private\s+and\s+blocked|resolves?\s+to\s+a\s+private\s+address|Unsupported\s+HTTP\s+target\s+protocol|response\s+(?:body\s+)?too\s+large)\b").unwrap()
});
static RATE_LIMIT_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:rate[_\s-]?limit(?:ed|s)?\s+(?:exceeded|reached|hit)|429\s+too\s+many\s+requests|too\s+many\s+requests)\b").unwrap()
});
static TOOL_INVALID_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:tool\s+input\s+(?:did\s+not\s+match|invalid)|invalid\s+tool\s+input)(?:\s+for\s+['"]?([\w\-.]+)['"]?|[: ]+['"]?([\w\-.]+)['"]?)?"#).unwrap()
});
static TOOL_NOT_FOUND_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)tool\s+['"]?([\w\-.]+)['"]?\s+not\s+found"#).unwrap());
static IDENTIFIER_UNSAFE_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^\w\-.]").unwrap());

static AI_PROVIDER_REASONS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    vec![
        (
            Regex::new(r"(?i)\bcontext[_\s]?length(?:_exceeded)?\b|\bcontext\s+too\s+long\b")
                .unwrap(),
            "context too long",
        ),
        (
            Regex::new(r"(?i)\binsufficient_quota\b|\bquota\s+exceeded\b").unwrap(),
            "quota exceeded",
        ),
        (
            Regex::new(r"(?i)\brate[_\s-]?limit(?:ed|s)?\b").unwrap(),
            "rate limit",
        ),
        (
            Regex::new(r"(?i)\bmodel\s+not\s+found\b|\bunknown\s+model\b").unwrap(),
            "model not found",
        ),
    ]
});

static AI_STOP_REASONS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    vec![
        (
            Regex::new(r"(?i)(?:^|:\s*)refusal(?::|\b)|\bprovider\s+refused\b").unwrap(),
            "request refused",
        ),
        (
            Regex::new(r#"(?i)(?:^|:\s*)truncated(?::|\b)|stop_reason["'\s:=]+max_tokens|\boutput\s+(?:token\s+)?limit\b|\bmodel_context_window_exceeded\b"#).unwrap(),
            "output truncated",
        ),
    ]
});

pub fn is_network_failure(text: &str) -> bool {
    DNS_FAILURE_PATTERN.is_match(text) || CONNECTION_FAILURE_PATTERN.is_match(text)
}

pub fn is_timeout_failure(text: &str) -> bool {
    TIMEOUT_FAILURE_PATTERN.is_match(text)
}

pub fn normalize_json(raw: Option<&str>, ctx: SignatureContext<'_>) -> SignatureResult {
    let value = raw
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or(Value::Null);
    normalize(&value, ctx)
}

pub fn normalize(err_value: &Value, ctx: SignatureContext<'_>) -> SignatureResult {
    let node_type = if ctx.node_type.is_empty() {
        "node"
    } else {
        ctx.node_type
    };
    let message = read_error_message(err_value);
    let err_obj = err_value.as_object();

    // 1. Secret missing
    let mut secret_name = String::new();
    if let Some(obj) = err_obj
        && obj.get("code").and_then(Value::as_str) == Some("E_SECRET_MISSING")
        && let Some(name) = obj.get("secret").and_then(Value::as_str)
    {
        secret_name = name.to_owned();
    }
    if secret_name.is_empty() {
        secret_name = match_secret_missing(&message);
    }
    if !secret_name.is_empty() {
        return SignatureResult {
            signature: format!(
                "Missing secret: {}",
                scrub_secret_shapes(&sanitize_identifier(&secret_name))
            ),
            category: "secret_missing",
            suggested_owner: "ops",
        };
    }

    if let Some(obj) = err_obj
        && obj.get("code").and_then(Value::as_str) == Some("worker_stalled")
    {
        return SignatureResult {
            signature: format!("Worker stalled on {node_type} node"),
            category: "unknown",
            suggested_owner: "platform",
        };
    }

    // 2. HTTP error
    let mut status = 0_i64;
    if let Some(obj) = err_obj
        && let Some(num) = obj.get("statusCode").and_then(Value::as_f64)
    {
        status = num as i64;
    }
    if status == 0
        && let Some(caps) = HTTP_STATUS_PATTERN.captures(&message)
        && let Some(m) = caps.get(1)
    {
        status = m.as_str().parse::<i64>().unwrap_or(0);
    }
    if (400..600).contains(&status) {
        return SignatureResult {
            signature: format!("HTTP {status} on {node_type} node"),
            category: "http_error",
            suggested_owner: "workflow_author",
        };
    }

    // 3. Network failures
    let dns_failure = DNS_FAILURE_PATTERN.is_match(&message);
    if is_network_failure(&message) || is_timeout_failure(&message) {
        let label = if dns_failure {
            "DNS lookup failed"
        } else {
            "Network timeout"
        };
        return SignatureResult {
            signature: format!("{label} on {node_type} node"),
            category: "network_timeout",
            suggested_owner: "workflow_author",
        };
    }

    // 3b. Generic rate limit (no AI context)
    let mut ai_context = matches!(node_type, "ai" | "agent" | "multi_agent");
    if let Some(obj) = err_obj
        && (obj.get("provider").and_then(Value::as_str).is_some()
            || obj.get("aiError").and_then(Value::as_str).is_some())
    {
        ai_context = true;
    }
    if !ai_context && RATE_LIMIT_PATTERN.is_match(&message) {
        return SignatureResult {
            signature: format!("Rate limited on {node_type} node"),
            category: "http_error",
            suggested_owner: "workflow_author",
        };
    }

    // 3c. HTTP guard failures
    if HTTP_GUARD_PATTERN.is_match(&message) {
        return SignatureResult {
            signature: format!("HTTP guard failed on {node_type} node"),
            category: "http_error",
            suggested_owner: "workflow_author",
        };
    }

    // 4. AI provider
    if let Some(reason) = match_ai_provider_reason(err_obj, &message, ai_context) {
        return SignatureResult {
            signature: format!("{} {reason}", infer_ai_provider(err_obj)),
            category: "ai_provider",
            suggested_owner: "platform",
        };
    }

    // 5. Parse error
    if PARSE_ERROR_PATTERN.is_match(&message) {
        return SignatureResult {
            signature: format!("Parse error in {node_type} node"),
            category: "parse_error",
            suggested_owner: "workflow_author",
        };
    }

    // 6. Tool-shape errors
    if let Some((kind, tool)) = match_tool_error(&message) {
        let labeled = if ctx.tool_name.is_empty() {
            tool
        } else {
            ctx.tool_name.to_owned()
        };
        let clean_tool = if labeled.is_empty() {
            "tool".to_owned()
        } else {
            scrub_secret_shapes(&sanitize_identifier(&labeled))
        };
        let verb = if kind == "not_found" {
            "Tool not found"
        } else {
            "Invalid tool input"
        };
        return SignatureResult {
            signature: format!("{verb}: {clean_tool}"),
            category: "tool_input",
            suggested_owner: "workflow_author",
        };
    }

    // 7. Fallback
    SignatureResult {
        signature: truncate(
            &scrub_secret_shapes(&message),
            FALLBACK_SIGNATURE_MAX_LENGTH,
        ),
        category: "unknown",
        suggested_owner: "workflow_author",
    }
}

fn match_secret_missing(message: &str) -> String {
    for pattern in [
        &*SECRET_NOT_FOUND_PATTERN,
        &*ENV_MISSING_PATTERN,
        &*CREDENTIAL_MISSING_PATTERN,
        &*MISSING_SECRET_PATTERN,
    ] {
        if let Some(caps) = pattern.captures(message)
            && let Some(m) = caps.get(1)
            && !m.as_str().is_empty()
        {
            return m.as_str().to_owned();
        }
    }
    String::new()
}

fn match_ai_provider_reason(
    err_obj: Option<&serde_json::Map<String, Value>>,
    message: &str,
    ai_context: bool,
) -> Option<&'static str> {
    let haystack = if let Some(obj) = err_obj
        && let Some(ai_error) = obj.get("aiError").and_then(Value::as_str)
    {
        format!("{ai_error} {message}")
    } else {
        message.to_owned()
    };
    for (pattern, reason) in AI_PROVIDER_REASONS.iter() {
        if pattern.is_match(&haystack) {
            return Some(reason);
        }
    }
    if !ai_context {
        return None;
    }
    for (pattern, reason) in AI_STOP_REASONS.iter() {
        if pattern.is_match(&haystack) {
            return Some(reason);
        }
    }
    None
}

fn infer_ai_provider(err_obj: Option<&serde_json::Map<String, Value>>) -> &'static str {
    if let Some(obj) = err_obj
        && let Some(provider) = obj.get("provider").and_then(Value::as_str)
    {
        match provider.to_ascii_lowercase().as_str() {
            "openai" => return "OpenAI",
            "anthropic" => return "Anthropic",
            _ => {}
        }
    }
    "AI"
}

fn match_tool_error(message: &str) -> Option<(&'static str, String)> {
    if let Some(caps) = TOOL_NOT_FOUND_PATTERN.captures(message) {
        let tool = caps.get(1).map(|m| m.as_str()).unwrap_or("").to_owned();
        return Some(("not_found", tool));
    }
    if let Some(caps) = TOOL_INVALID_PATTERN.captures(message) {
        let tool = caps
            .get(1)
            .or_else(|| caps.get(2))
            .map(|m| m.as_str())
            .unwrap_or("")
            .to_owned();
        return Some(("invalid", tool));
    }
    None
}

fn read_error_message(err_value: &Value) -> String {
    match err_value {
        Value::String(s) => s.clone(),
        Value::Object(map) => {
            if let Some(msg) = map.get("message").and_then(Value::as_str) {
                return msg.to_owned();
            }
            if let Some(err) = map.get("error").and_then(Value::as_str) {
                return err.to_owned();
            }
            "Unknown error".to_owned()
        }
        _ => "Unknown error".to_owned(),
    }
}

fn sanitize_identifier(input: &str) -> String {
    let cleaned = IDENTIFIER_UNSAFE_PATTERN.replace_all(input, "");
    if cleaned.len() > 64 {
        cleaned[..64].to_owned()
    } else {
        cleaned.into_owned()
    }
}

fn truncate(input: &str, max_length: usize) -> String {
    let chars: Vec<char> = input.chars().collect();
    if chars.len() <= max_length {
        return input.to_owned();
    }
    let head: String = chars[..max_length - 1].iter().collect();
    format!("{}…", head.trim_end_matches([' ', '\t', '\n']))
}

/* ------------------------------ clustering ------------------------------ */

#[derive(Debug, Clone)]
pub struct FailureSample {
    pub source: &'static str,
    pub id: String,
    pub workflow_id: String,
    pub workflow_name: String,
    pub run_id: String,
    pub node_id: String,
    pub node_type: String,
    pub tool_name: String,
    pub error_json: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClusterWorkflow {
    pub workflow_id: String,
    pub workflow_name: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClusterSampleRef {
    pub source: &'static str,
    pub id: String,
    pub run_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FailureCluster {
    pub signature: String,
    pub category: &'static str,
    pub frequency: usize,
    pub affected_workflows: Vec<ClusterWorkflow>,
    pub first_seen: String,
    pub last_seen: String,
    pub suggested_owner: &'static str,
    pub samples: Vec<ClusterSampleRef>,
    pub recurred_after_recovery: bool,
}

pub fn cluster_failure_samples(samples: Vec<FailureSample>) -> Vec<FailureCluster> {
    struct Slot {
        sample: FailureSample,
        order: usize,
    }
    let mut deduped: HashMap<String, Slot> = HashMap::new();
    let mut order_counter = 0_usize;
    for sample in samples {
        let key = format!("{}:{}", sample.run_id, sample.node_id);
        match deduped.get_mut(&key) {
            None => {
                deduped.insert(
                    key,
                    Slot {
                        sample,
                        order: order_counter,
                    },
                );
                order_counter += 1;
            }
            Some(existing) => {
                if existing.sample.source != "dead_letter" && sample.source == "dead_letter" {
                    existing.sample = sample;
                }
            }
        }
    }

    let mut slots: Vec<Slot> = deduped.into_values().collect();
    slots.sort_by_key(|s| s.order);

    struct Acc {
        signature: String,
        category: &'static str,
        frequency: usize,
        suggested_owner: &'static str,
        samples: Vec<ClusterSampleRef>,
        workflows: HashMap<String, (usize, ClusterWorkflow)>,
        wf_order: usize,
        first: DateTime<Utc>,
        last: DateTime<Utc>,
    }

    let mut clusters: HashMap<String, Acc> = HashMap::new();
    let mut sig_order: Vec<String> = Vec::new();

    for slot in slots {
        let sample = slot.sample;
        let result = normalize_json(
            sample.error_json.as_deref(),
            SignatureContext {
                node_type: &sample.node_type,
                node_id: &sample.node_id,
                tool_name: &sample.tool_name,
            },
        );
        let acc = match clusters.get_mut(&result.signature) {
            Some(existing) => existing,
            None => {
                sig_order.push(result.signature.clone());
                clusters.insert(
                    result.signature.clone(),
                    Acc {
                        signature: result.signature.clone(),
                        category: result.category,
                        frequency: 0,
                        suggested_owner: result.suggested_owner,
                        samples: Vec::new(),
                        workflows: HashMap::new(),
                        wf_order: 0,
                        first: sample.created_at,
                        last: sample.created_at,
                    },
                );
                clusters.get_mut(&result.signature).unwrap()
            }
        };
        acc.frequency += 1;
        if sample.created_at < acc.first {
            acc.first = sample.created_at;
        }
        if sample.created_at > acc.last {
            acc.last = sample.created_at;
        }
        match acc.workflows.get_mut(&sample.workflow_id) {
            Some((_, wf)) => wf.count += 1,
            None => {
                let ord = acc.wf_order;
                acc.wf_order += 1;
                acc.workflows.insert(
                    sample.workflow_id.clone(),
                    (
                        ord,
                        ClusterWorkflow {
                            workflow_id: sample.workflow_id,
                            workflow_name: scrub_secret_shapes(&sample.workflow_name),
                            count: 1,
                        },
                    ),
                );
            }
        }
        if acc.samples.len() < CLUSTER_SAMPLE_LIMIT {
            acc.samples.push(ClusterSampleRef {
                source: sample.source,
                id: sample.id,
                run_id: sample.run_id,
            });
        }
    }

    let mut out: Vec<FailureCluster> = Vec::with_capacity(sig_order.len());
    for sig in sig_order {
        let acc = clusters.remove(&sig).unwrap();
        let mut wf_list: Vec<(usize, ClusterWorkflow)> = acc.workflows.into_values().collect();
        wf_list.sort_by(|a, b| b.1.count.cmp(&a.1.count).then_with(|| a.0.cmp(&b.0)));
        out.push(FailureCluster {
            signature: acc.signature,
            category: acc.category,
            frequency: acc.frequency,
            affected_workflows: wf_list.into_iter().map(|(_, w)| w).collect(),
            first_seen: format_millis_utc(acc.first),
            last_seen: format_millis_utc(acc.last),
            suggested_owner: acc.suggested_owner,
            samples: acc.samples,
            recurred_after_recovery: false,
        });
    }
    out.sort_by(|a, b| {
        b.frequency
            .cmp(&a.frequency)
            .then_with(|| a.signature.cmp(&b.signature))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn normalizes_core_error_families() {
        let http = normalize_json(
            Some(r#"{"statusCode":401,"message":"Unauthorized"}"#),
            SignatureContext {
                node_type: "http",
                ..Default::default()
            },
        );
        assert_eq!(http.signature, "HTTP 401 on http node");
        assert_eq!(http.category, "http_error");

        let sec = normalize_json(
            Some(r#"{"code":"E_SECRET_MISSING","secret":"STRIPE_KEY"}"#),
            SignatureContext::default(),
        );
        assert_eq!(sec.signature, "Missing secret: STRIPE_KEY");
        assert_eq!(sec.suggested_owner, "ops");

        let empty = normalize_json(None, SignatureContext::default());
        assert_eq!(empty.signature, "Unknown error");
    }

    #[test]
    fn clusters_dedupe_prefers_dead_letter_and_orders_by_frequency() {
        let t1 = Utc.with_ymd_and_hms(2026, 5, 1, 10, 0, 0).unwrap();
        let t2 = Utc.with_ymd_and_hms(2026, 5, 1, 11, 0, 0).unwrap();
        let clusters = cluster_failure_samples(vec![
            FailureSample {
                source: "failed_run_node",
                id: "r1:n1".into(),
                workflow_id: "wf1".into(),
                workflow_name: "Order Flow".into(),
                run_id: "r1".into(),
                node_id: "n1".into(),
                node_type: "http".into(),
                tool_name: String::new(),
                error_json: Some(r#"{"statusCode":502}"#.into()),
                created_at: t1,
            },
            FailureSample {
                source: "dead_letter",
                id: "dl1".into(),
                workflow_id: "wf1".into(),
                workflow_name: "Order Flow".into(),
                run_id: "r1".into(),
                node_id: "n1".into(),
                node_type: "http".into(),
                tool_name: String::new(),
                error_json: Some(r#"{"statusCode":502}"#.into()),
                created_at: t2,
            },
        ]);
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].frequency, 1);
        assert_eq!(clusters[0].samples[0].source, "dead_letter");
    }
}
