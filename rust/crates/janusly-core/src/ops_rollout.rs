use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::orgconfig::scrub_secret_shapes;
use crate::signature::SignatureResult;
use crate::tools::builtin_catalog_entries;
use crate::wire::format_rfc3339_nano;
use crate::workflow::{RecoveryContract, Workflow};

/* ---------------------------- Rollout Rules ------------------------------- */

pub const WORKFLOW_ROLLOUT_TRAFFIC_MIN: i32 = 1;
pub const WORKFLOW_ROLLOUT_TRAFFIC_MAX: i32 = 50;
pub const WORKFLOW_ROLLOUT_SAMPLE_MIN: i32 = 5;
pub const WORKFLOW_ROLLOUT_SAMPLE_MAX: i32 = 100;
pub const WORKFLOW_ROLLOUT_SUCCESS_RATE_MIN: i32 = 1;
pub const WORKFLOW_ROLLOUT_SUCCESS_RATE_MAX: i32 = 100;
pub const RECOVERY_QUALIFICATION_DATASET_VERSION: &str = "1";

pub fn valid_rollout_bounds(
    traffic_percent: i32,
    minimum_sample_size: i32,
    minimum_success_rate_percent: i32,
) -> bool {
    (WORKFLOW_ROLLOUT_TRAFFIC_MIN..=WORKFLOW_ROLLOUT_TRAFFIC_MAX).contains(&traffic_percent)
        && (WORKFLOW_ROLLOUT_SAMPLE_MIN..=WORKFLOW_ROLLOUT_SAMPLE_MAX)
            .contains(&minimum_sample_size)
        && (WORKFLOW_ROLLOUT_SUCCESS_RATE_MIN..=WORKFLOW_ROLLOUT_SUCCESS_RATE_MAX)
            .contains(&minimum_success_rate_percent)
}

fn is_external_trigger_type(t: &str) -> bool {
    matches!(
        t,
        "schedule" | "email_received" | "file_dropped" | "mcp_server_event"
    )
}

fn external_trigger_contract(wf: &Workflow) -> String {
    let mut nodes: Vec<_> = wf
        .nodes
        .iter()
        .filter(|n| is_external_trigger_type(&n.node_type))
        .collect();
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    let triggers: Vec<Value> = nodes
        .into_iter()
        .map(|n| {
            json!({
                "config": Value::Object(n.config.clone()),
                "id": n.id,
                "type": n.node_type,
            })
        })
        .collect();
    serde_json::to_string(&triggers).unwrap_or_else(|_| "[]".to_owned())
}

pub fn have_compatible_workflow_rollout_triggers(baseline: &Workflow, canary: &Workflow) -> bool {
    external_trigger_contract(baseline) == external_trigger_contract(canary)
}

pub fn workflow_rollout_bucket(rollout_id: &str, assignment_key: &str) -> u32 {
    let pair = serde_json::to_vec(&[rollout_id, assignment_key]).unwrap_or_default();
    let digest = Sha256::digest(&pair);
    let n = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    n % 100
}

pub fn qualification_required(baseline: &Workflow, canary: &Workflow) -> bool {
    let is_v2 = |wf: &Workflow| {
        wf.recovery
            .as_ref()
            .and_then(|r| r.contract.as_ref())
            .is_some_and(|c| c.version == "2")
    };
    is_v2(baseline) || is_v2(canary)
}

#[derive(Debug, Clone, Copy)]
pub struct RolloutEvidence {
    pub canary_succeeded: i32,
    pub sample_size: i32,
    pub minimum_sample_size: i32,
    pub success_rate_percent: Option<f64>,
    pub minimum_success_rate_percent: i32,
}

impl RolloutEvidence {
    pub fn evaluate(
        canary_succeeded: i32,
        canary_failed: i32,
        minimum_sample_size: i32,
        minimum_success_rate_percent: i32,
    ) -> Self {
        let sample_size = canary_succeeded + canary_failed;
        let success_rate_percent = if sample_size > 0 {
            Some(((i64::from(canary_succeeded) * 100) as f64) / (f64::from(sample_size)))
        } else {
            None
        };
        Self {
            canary_succeeded,
            sample_size,
            minimum_sample_size,
            success_rate_percent,
            minimum_success_rate_percent,
        }
    }

    // Exact integer cross-multiplication avoids IEEE-754 boundary drift.
    pub fn meets_success_rate(self) -> bool {
        if self.sample_size <= 0 {
            return false;
        }
        i64::from(self.canary_succeeded) * 100
            >= i64::from(self.minimum_success_rate_percent) * i64::from(self.sample_size)
    }

    pub fn sufficient(self) -> bool {
        self.sample_size >= self.minimum_sample_size && self.meets_success_rate()
    }
}

/* --------------------- Recovery Autonomy Profile -------------------------- */

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryAutonomyFactor {
    pub capability: &'static str,
    pub required_level: i64,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryAutonomyCapabilitySet {
    pub observe: bool,
    pub recommend: bool,
    pub validate: bool,
    pub apply_with_approval: bool,
    pub autonomous_apply: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryAutonomyProfile {
    pub level: Option<i64>,
    pub source: &'static str,
    pub detector_ids: Vec<String>,
    pub unavailable_reason: Option<&'static str>,
    pub capabilities: RecoveryAutonomyCapabilitySet,
    pub factors: Vec<RecoveryAutonomyFactor>,
}

pub enum RecoveryFailureClass<'a> {
    Technical { failure: &'a str },
    Semantic { detector_id: &'a str },
}

fn build_autonomy_profile(
    level: Option<i64>,
    source: &'static str,
    detector_ids: Vec<String>,
    unavailable_reason: Option<&'static str>,
) -> RecoveryAutonomyProfile {
    let enabled = |floor: i64| level.is_some_and(|l| l >= floor);
    let factors = vec![
        RecoveryAutonomyFactor {
            capability: "observe",
            required_level: 0,
            enabled: enabled(0),
        },
        RecoveryAutonomyFactor {
            capability: "recommend",
            required_level: 1,
            enabled: enabled(1),
        },
        RecoveryAutonomyFactor {
            capability: "validate",
            required_level: 2,
            enabled: enabled(2),
        },
        RecoveryAutonomyFactor {
            capability: "apply_with_approval",
            required_level: 3,
            enabled: enabled(3),
        },
        RecoveryAutonomyFactor {
            capability: "autonomous_apply",
            required_level: 4,
            enabled: enabled(4),
        },
    ];
    RecoveryAutonomyProfile {
        level,
        source,
        detector_ids,
        unavailable_reason,
        capabilities: RecoveryAutonomyCapabilitySet {
            observe: enabled(0),
            recommend: enabled(1),
            validate: enabled(2),
            apply_with_approval: enabled(3),
            autonomous_apply: enabled(4),
        },
        factors,
    }
}

pub fn resolve_recovery_autonomy_profile(
    contract: Option<&RecoveryContract>,
    failure_class: RecoveryFailureClass<'_>,
) -> RecoveryAutonomyProfile {
    let semantic_ids = match failure_class {
        RecoveryFailureClass::Semantic { detector_id } => vec![detector_id.to_owned()],
        RecoveryFailureClass::Technical { .. } => Vec::new(),
    };
    let Some(contract) = contract else {
        return build_autonomy_profile(None, "unavailable", semantic_ids, Some("contract_missing"));
    };

    match failure_class {
        RecoveryFailureClass::Technical { failure } => {
            let key = if failure == "stalled_node" {
                "stalledNode"
            } else {
                "terminalNodeFailure"
            };
            if let Some(&override_level) = contract.failure.technical.autonomy.get(key) {
                return build_autonomy_profile(
                    Some(override_level),
                    "failure_override",
                    Vec::new(),
                    None,
                );
            }
            build_autonomy_profile(
                Some(contract.autonomy_level),
                "workflow_default",
                Vec::new(),
                None,
            )
        }
        RecoveryFailureClass::Semantic { detector_id } => {
            if contract.version != "2" {
                return build_autonomy_profile(
                    None,
                    "unavailable",
                    semantic_ids,
                    Some("failure_policy_missing"),
                );
            }
            for det in &contract.failure.semantic.detectors {
                if det.id != detector_id {
                    continue;
                }
                if let Some(level) = det.autonomy_level {
                    return build_autonomy_profile(
                        Some(level),
                        "failure_override",
                        vec![det.id.clone()],
                        None,
                    );
                }
                return build_autonomy_profile(
                    Some(contract.autonomy_level),
                    "workflow_default",
                    vec![det.id.clone()],
                    None,
                );
            }
            build_autonomy_profile(
                None,
                "unavailable",
                semantic_ids,
                Some("failure_policy_missing"),
            )
        }
    }
}

pub fn combine_recovery_autonomy_profiles(
    profiles: &[RecoveryAutonomyProfile],
) -> RecoveryAutonomyProfile {
    if profiles.is_empty() {
        return build_autonomy_profile(
            None,
            "unavailable",
            Vec::new(),
            Some("failure_policy_missing"),
        );
    }
    let mut detector_ids = Vec::new();
    let mut seen = HashSet::new();
    for item in profiles {
        for id in &item.detector_ids {
            if seen.insert(id.clone()) {
                detector_ids.push(id.clone());
            }
        }
    }
    for item in profiles {
        if item.level.is_none() {
            let reason = item
                .unavailable_reason
                .filter(|r| !r.is_empty())
                .unwrap_or("failure_policy_missing");
            return build_autonomy_profile(None, "unavailable", detector_ids, Some(reason));
        }
    }
    let mut minimum = profiles[0].level.expect("checked above");
    for item in &profiles[1..] {
        let lvl = item.level.expect("checked above");
        if lvl < minimum {
            minimum = lvl;
        }
    }
    let source = if profiles.len() == 1 {
        profiles[0].source
    } else {
        "strictest_failure"
    };
    build_autonomy_profile(Some(minimum), source, detector_ids, None)
}

/* --------------------- Run Investigation Engine --------------------------- */

static SECRET_TEMPLATE_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{\s*(secret|env)\.").expect("valid secret template regex"));

const UPSTREAM_NEAR_MIN_SECS: i64 = 5 * 60;

#[derive(Debug, Clone, Default)]
pub struct StepCredentialUse {
    pub names: Vec<String>,
    pub complete: bool,
}

fn is_credential_silent_node_type(node_type: &str) -> bool {
    matches!(
        node_type,
        "noop"
            | "transform"
            | "condition"
            | "http"
            | "wait_until"
            | "webhook"
            | "approval"
            | "human_form"
            | "tool"
            | "parallel_fork"
            | "join"
            | "loop"
            | "webhook_received"
            | "router"
            | "email_received"
            | "file_dropped"
            | "schedule"
            | "pagerduty_incident"
    )
}

fn is_supported_webhook_provider(name: &str) -> bool {
    matches!(name, "stripe" | "github" | "linear" | "shopify" | "twilio")
}

fn builtin_tool_accepts_credential(tool_name: &str) -> Option<bool> {
    let entries = builtin_catalog_entries();
    let idx = entries
        .binary_search_by(|e| e.name.as_str().cmp(tool_name))
        .ok()?;
    let has_cred = entries[idx]
        .input_fields
        .iter()
        .any(|f| f.name == "credential");
    Some(has_cred)
}

pub fn step_credentials(wf: &Workflow) -> HashMap<String, StepCredentialUse> {
    let mut out = HashMap::with_capacity(wf.nodes.len());
    for node in &wf.nodes {
        let mut use_info = StepCredentialUse {
            names: Vec::new(),
            complete: is_credential_silent_node_type(&node.node_type),
        };
        let mut check_builtin = |tool_name: &str, input: Option<&Map<String, Value>>| {
            if tool_name.is_empty() {
                use_info.complete = false;
                return;
            }
            match builtin_tool_accepts_credential(tool_name) {
                None => {
                    use_info.complete = false;
                }
                Some(accepts_cred) => {
                    if accepts_cred
                        && let Some(cred) = input
                            .and_then(|i| i.get("credential"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        use_info.names.push(cred.to_owned());
                    }
                }
            }
        };

        match node.node_type.as_str() {
            "tool" => {
                let name = node
                    .config
                    .get("tool")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let input = node.config.get("input").and_then(Value::as_object);
                check_builtin(name, input);
            }
            "loop" => {
                if node
                    .config
                    .get("mode")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    == Some("for_each")
                {
                    let name = node
                        .config
                        .get("tool")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    let input = node.config.get("input").and_then(Value::as_object);
                    check_builtin(name, input);
                }
            }
            "agent" => {
                if let Some(name) = node
                    .config
                    .get("tool")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let input = node.config.get("toolInput").and_then(Value::as_object);
                    check_builtin(name, input);
                }
            }
            "multi_agent" => {
                if let Some(agents) = node.config.get("agents").and_then(Value::as_array) {
                    for raw in agents {
                        if let Some(obj) = raw.as_object()
                            && let Some(name) = obj
                                .get("tool")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        {
                            let input = obj.get("toolInput").and_then(Value::as_object);
                            check_builtin(name, input);
                        }
                    }
                }
            }
            "webhook_received" => {
                if let Some(provider) = node
                    .config
                    .get("provider")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && is_supported_webhook_provider(provider)
                    && let Some(cred) = node
                        .config
                        .get("webhookCredential")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    use_info.names.push(cred.to_owned());
                }
            }
            "pagerduty_incident" => {
                if let Some(cred) = node
                    .config
                    .get("webhookCredential")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    use_info.names.push(cred.to_owned());
                }
            }
            _ => {}
        }
        out.insert(node.id.clone(), use_info);
    }
    out
}

pub fn config_has_secret_template(config: &Map<String, Value>) -> bool {
    let raw = serde_json::to_string(config).unwrap_or_default();
    SECRET_TEMPLATE_PATTERN.is_match(&raw)
}

#[derive(Debug, Clone)]
pub struct UpstreamReading {
    pub name: String,
    pub successful: bool,
    pub degraded: bool,
    pub checked_at: Option<DateTime<Utc>>,
    pub interval_secs: i64,
}

impl UpstreamReading {
    fn near(&self, failed_at: DateTime<Utc>) -> bool {
        let Some(checked) = self.checked_at else {
            return false;
        };
        let gap = (checked - failed_at).num_seconds().abs();
        let window = (self.interval_secs * 2).max(UPSTREAM_NEAR_MIN_SECS);
        gap <= window
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InvestigationEvidence {
    pub kind: &'static str,
    pub run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hypothesis {
    pub id: &'static str,
    pub verdict: &'static str,
    pub reason: &'static str,
    pub params: Map<String, Value>,
    pub evidence: Vec<InvestigationEvidence>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InvestigationAction {
    pub kind: &'static str,
    pub dead_letter_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Investigation {
    pub run_id: String,
    pub node_id: String,
    pub workflow_name: String,
    pub signature: String,
    pub category: String,
    pub hypotheses: Vec<Hypothesis>,
    pub conclusion: String,
    pub action: Option<InvestigationAction>,
    pub generated_at: String,
}

pub struct InvestigationFacts {
    pub run_id: String,
    pub node_id: String,
    pub workflow_name: String,
    pub result: SignatureResult,
    pub has_error: bool,
    pub uses_credential: bool,
    pub credentials_complete: bool,
    pub expired_credential: String,
    pub expired_at: Option<DateTime<Utc>>,
    pub failed_at: DateTime<Utc>,
    pub now: DateTime<Utc>,
    pub version: i32,
    pub same_version_success: String,
    pub older_success: String,
    pub older_version: i32,
    pub outside_version: bool,
    pub upstream_visible: bool,
    pub upstream_tags: Vec<String>,
    pub upstream: Vec<UpstreamReading>,
    pub step_runs: usize,
    pub step_same_failures: usize,
    pub dead_letter_id: String,
    pub can_fix: bool,
}

impl InvestigationFacts {
    fn failed_step(&self) -> InvestigationEvidence {
        InvestigationEvidence {
            kind: "failed_step",
            run_id: self.run_id.clone(),
            node_id: Some(self.node_id.clone()),
        }
    }
}

fn build_hypothesis(
    id: &'static str,
    verdict: &'static str,
    reason: &'static str,
    params: Map<String, Value>,
    evidence: Vec<InvestigationEvidence>,
) -> Hypothesis {
    let mut unique = Vec::with_capacity(evidence.len());
    let mut seen = HashSet::new();
    for item in evidence {
        if seen.insert(item.run_id.clone()) {
            unique.push(item);
        }
    }
    Hypothesis {
        id,
        verdict,
        reason,
        params,
        evidence: unique,
    }
}

fn network_hypothesis(f: &InvestigationFacts) -> Hypothesis {
    if !f.has_error {
        return build_hypothesis(
            "network",
            "inconclusive",
            "no_error",
            Map::new(),
            Vec::new(),
        );
    }
    if f.result.category == "network_timeout" {
        let reason = if f.result.signature.starts_with("DNS lookup failed") {
            "network_dns"
        } else {
            "network_failed"
        };
        let mut params = Map::new();
        params.insert("signature".to_owned(), json!(f.result.signature));
        params.insert("count".to_owned(), json!(f.step_same_failures.max(1)));
        params.insert("runs".to_owned(), json!(f.step_runs.max(1)));
        return build_hypothesis(
            "network",
            "validated",
            reason,
            params,
            vec![f.failed_step()],
        );
    }
    if f.result.category == "unknown" {
        return build_hypothesis(
            "network",
            "inconclusive",
            "error_unclassified",
            Map::new(),
            vec![f.failed_step()],
        );
    }
    let mut params = Map::new();
    params.insert("category".to_owned(), json!(f.result.category));
    build_hypothesis(
        "network",
        "ruled_out",
        "network_other_category",
        params,
        vec![f.failed_step()],
    )
}

fn credential_hypothesis(f: &InvestigationFacts) -> Hypothesis {
    let mut sig_params = Map::new();
    sig_params.insert("signature".to_owned(), json!(f.result.signature));
    let rejected =
        f.result.signature.starts_with("HTTP 401 ") || f.result.signature.starts_with("HTTP 403 ");
    let expired_params = f.expired_at.map(|exp| {
        let mut m = Map::new();
        m.insert("credential".to_owned(), json!(f.expired_credential));
        m.insert(
            "expiredAt".to_owned(),
            json!(exp.to_rfc3339_opts(SecondsFormat::Secs, true)),
        );
        m
    });
    if f.result.category == "secret_missing" {
        return build_hypothesis(
            "credential",
            "validated",
            "credential_missing",
            sig_params,
            vec![f.failed_step()],
        );
    }
    if rejected {
        if let Some(exp) = expired_params {
            return build_hypothesis(
                "credential",
                "validated",
                "credential_expired",
                exp,
                vec![f.failed_step()],
            );
        }
        return build_hypothesis(
            "credential",
            "validated",
            "credential_rejected",
            sig_params,
            vec![f.failed_step()],
        );
    }
    if let Some(exp) = expired_params {
        return build_hypothesis(
            "credential",
            "inconclusive",
            "credential_expired_unconfirmed",
            exp,
            vec![f.failed_step()],
        );
    }
    if !f.has_error {
        return build_hypothesis(
            "credential",
            "inconclusive",
            "no_error",
            Map::new(),
            Vec::new(),
        );
    }
    if f.credentials_complete && !f.uses_credential {
        return build_hypothesis(
            "credential",
            "ruled_out",
            "credential_unused",
            Map::new(),
            vec![f.failed_step()],
        );
    }
    build_hypothesis(
        "credential",
        "inconclusive",
        "credential_unproven",
        Map::new(),
        vec![f.failed_step()],
    )
}

fn upstream_hypothesis(f: &InvestigationFacts) -> Hypothesis {
    if !f.upstream_visible {
        return build_hypothesis(
            "upstream",
            "inconclusive",
            "upstream_hidden",
            Map::new(),
            Vec::new(),
        );
    }
    if f.upstream_tags.is_empty() {
        return build_hypothesis(
            "upstream",
            "inconclusive",
            "upstream_unwatched",
            Map::new(),
            Vec::new(),
        );
    }
    let mut read: Vec<&str> = Vec::new();
    for reading in &f.upstream {
        if !reading.successful {
            continue;
        }
        if reading.degraded && reading.near(f.failed_at) {
            let mut params = Map::new();
            params.insert("source".to_owned(), json!(reading.name));
            return build_hypothesis(
                "upstream",
                "validated",
                "upstream_degraded",
                params,
                Vec::new(),
            );
        }
        read.push(reading.name.as_str());
    }
    if read.is_empty() {
        return build_hypothesis(
            "upstream",
            "inconclusive",
            "upstream_unchecked",
            Map::new(),
            Vec::new(),
        );
    }
    let mut params = Map::new();
    params.insert("sources".to_owned(), json!(read.join(", ")));
    build_hypothesis(
        "upstream",
        "inconclusive",
        "upstream_current_only",
        params,
        Vec::new(),
    )
}

fn change_hypothesis(f: &InvestigationFacts) -> Hypothesis {
    if f.version == 0 {
        return build_hypothesis(
            "change",
            "inconclusive",
            "change_unsaved",
            Map::new(),
            Vec::new(),
        );
    }
    if !f.same_version_success.is_empty() {
        let baseline = InvestigationEvidence {
            kind: "last_success",
            run_id: f.same_version_success.clone(),
            node_id: None,
        };
        let mut params = Map::new();
        params.insert("version".to_owned(), json!(f.version));
        let (verdict, reason) = if f.outside_version {
            ("inconclusive", "change_outside_version")
        } else {
            ("ruled_out", "change_same_version")
        };
        return build_hypothesis("change", verdict, reason, params, vec![baseline]);
    }
    if !f.older_success.is_empty() {
        let mut params = Map::new();
        params.insert("from".to_owned(), json!(f.older_version));
        params.insert("to".to_owned(), json!(f.version));
        return build_hypothesis(
            "change",
            "validated",
            "change_new_version",
            params,
            vec![InvestigationEvidence {
                kind: "last_success",
                run_id: f.older_success.clone(),
                node_id: None,
            }],
        );
    }
    let mut params = Map::new();
    params.insert("version".to_owned(), json!(f.version));
    build_hypothesis(
        "change",
        "inconclusive",
        "change_no_baseline",
        params,
        Vec::new(),
    )
}

pub fn evaluate_investigation(f: &InvestigationFacts) -> Investigation {
    let hypotheses = vec![
        network_hypothesis(f),
        credential_hypothesis(f),
        upstream_hypothesis(f),
        change_hypothesis(f),
    ];
    let conclusion = hypotheses
        .iter()
        .find(|h| h.verdict == "validated")
        .map(|h| h.id.to_owned())
        .unwrap_or_default();
    let action = if !conclusion.is_empty() && f.can_fix && !f.dead_letter_id.is_empty() {
        Some(InvestigationAction {
            kind: "open_recovery",
            dead_letter_id: f.dead_letter_id.clone(),
        })
    } else {
        None
    };
    Investigation {
        run_id: f.run_id.clone(),
        node_id: f.node_id.clone(),
        workflow_name: scrub_secret_shapes(&f.workflow_name),
        signature: f.result.signature.clone(),
        category: f.result.category.to_owned(),
        hypotheses,
        conclusion,
        action,
        generated_at: format_rfc3339_nano(f.now),
    }
}

pub fn investigation_step_window() -> ChronoDuration {
    ChronoDuration::days(30)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::parse_workflow;

    #[test]
    fn rollout_evidence_uses_exact_integer_cross_multiplication() {
        let ev = RolloutEvidence::evaluate(29, 21, 50, 58);
        assert!(ev.sufficient());
        let bad = RolloutEvidence::evaluate(28, 22, 50, 58);
        assert!(!bad.sufficient());
        let small = RolloutEvidence::evaluate(4, 0, 5, 50);
        assert!(!small.sufficient());
    }

    #[test]
    fn rollout_trigger_compatibility_checks_external_triggers_only() {
        let b = parse_workflow(
            br#"{"nodes":[{"id":"t","type":"schedule","config":{"cronExpression":"0 9 * * *"}},{"id":"a","type":"noop","config":{}}],"edges":[{"from":"t","to":"a"}]}"#,
        )
        .unwrap();
        let c_ok = parse_workflow(
            br#"{"nodes":[{"id":"t","type":"schedule","config":{"cronExpression":"0 9 * * *"}},{"id":"b","type":"noop","config":{}}],"edges":[{"from":"t","to":"b"}]}"#,
        )
        .unwrap();
        let c_bad = parse_workflow(
            br#"{"nodes":[{"id":"t","type":"schedule","config":{"cronExpression":"0 10 * * *"}},{"id":"b","type":"noop","config":{}}],"edges":[{"from":"t","to":"b"}]}"#,
        )
        .unwrap();
        assert!(have_compatible_workflow_rollout_triggers(&b, &c_ok));
        assert!(!have_compatible_workflow_rollout_triggers(&b, &c_bad));
    }

    #[test]
    fn autonomy_profile_fails_closed_when_contract_missing() {
        let profile = resolve_recovery_autonomy_profile(
            None,
            RecoveryFailureClass::Semantic {
                detector_id: "det-1",
            },
        );
        assert_eq!(profile.level, None);
        assert_eq!(profile.source, "unavailable");
        assert_eq!(profile.unavailable_reason, Some("contract_missing"));
        assert!(!profile.capabilities.observe);
        assert_eq!(profile.detector_ids, vec!["det-1"]);
    }

    #[test]
    fn investigation_validates_dns_network_and_rules_out_unused_credential() {
        let now = Utc::now();
        let facts = InvestigationFacts {
            run_id: "run-1".to_owned(),
            node_id: "fetch".to_owned(),
            workflow_name: "Demo".to_owned(),
            result: SignatureResult {
                signature: "DNS lookup failed: demo.invalid".to_owned(),
                category: "network_timeout",
                suggested_owner: "",
            },
            has_error: true,
            uses_credential: false,
            credentials_complete: true,
            expired_credential: String::new(),
            expired_at: None,
            failed_at: now,
            now,
            version: 1,
            same_version_success: String::new(),
            older_success: String::new(),
            older_version: 0,
            outside_version: false,
            upstream_visible: true,
            upstream_tags: Vec::new(),
            upstream: Vec::new(),
            step_runs: 3,
            step_same_failures: 2,
            dead_letter_id: "dlq-1".to_owned(),
            can_fix: true,
        };
        let inv = evaluate_investigation(&facts);
        assert_eq!(inv.conclusion, "network");
        assert_eq!(inv.hypotheses[0].reason, "network_dns");
        assert_eq!(inv.hypotheses[1].verdict, "ruled_out");
        assert_eq!(inv.hypotheses[1].reason, "credential_unused");
        assert_eq!(
            inv.action.as_ref().map(|a| a.dead_letter_id.as_str()),
            Some("dlq-1")
        );
    }
}
