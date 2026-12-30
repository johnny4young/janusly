use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{Duration as ChronoDuration, Utc};
use janusly_core::ai::{
    AiError, CallContext, GenerateTextInput, GenerateTextResult, ai_safe_operator_text,
    parse_json_value_bounded, workflow_contains_unsafe_provider_secret,
};
use janusly_core::authoring::{
    AUTHORING_EXPERIENCE_POLICY_VERSION, AssuranceCompilation, AuthorityChange, Binding,
    BindingReport, BriefCompilation, CompileBriefRequest, DecisionReceipt, DecisionRequest,
    DescriptiveEdit, ExperienceCandidate, ExperienceList, ExperienceRecord, ExperienceReference,
    ExperienceWorkflowDecision, GENERATE_SYSTEM_PROMPT, IntentBrief, MAX_BRIEF_PROMPT_CHARS,
    MAX_DECISION_REQUEST_BYTES, MAX_DECISION_RESULT_BYTES, MAX_EXPERIENCE_CANDIDATES,
    MAX_EXPERIENCE_SOURCE_BYTES, ProposalChanges, ProposalDiff, bind_proposal, bind_workflow_json,
    canonical_experience_key, capability_prompt_block, compare_proposal,
    compare_workflow_documents, compatible_experience_source, compile_brief,
    compile_workflow_assurance, compile_workflow_assurance_document, compose_guidance_block,
    compose_repair_prompt, contract_issue_fields, copy_experience_proposal, deterministic_workflow,
    distinct_issue_codes, experience_consent_days, guarded_incomplete_workflow,
    has_unbound_capability_identity, is_canonical_pagerduty, issue_summary,
    missing_prompt_template_references, parse_proposal_baseline, proposal_generation_prompt,
    propose_rules_decision, reference_retry_nudge, same_decision_receipt,
    summarize_authority_change, supported_descriptive_edits, valid_experience_id,
    validate_decision_request, validate_experience_registration, validate_generated_workflow,
    validate_generated_workflow_candidate,
};
use janusly_core::authoring_pagerduty::compile_pagerduty_workflow;
use janusly_core::rbac::{Mode, Role};
use janusly_core::tools::{AuthoringCatalog, CATALOG_SCHEMA_VERSION};
use janusly_core::workflow::{
    DomainIssue, ReadinessIssue, ReadinessOptions, Workflow, canonical_workflow_document,
    check_workflow_readiness, parse_workflow,
};
use janusly_db::authoring::{self as db_auth, NewAuthoringExperience, NewHandoff};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row, insert_audit_log_row_tx};
use janusly_db::prompts::{HandoffRow, get_handoff};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::ai_runtime::{
    AnthropicClient, BudgetCheckResult, check_org_budget, gate_budget, guarded_generate_text,
    load_org_config_map, resolve_ai_config,
};
use crate::auth::{AuthContext, RouteGate};
use crate::ratelimit::RateLimitOptions;
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::prompts::{HandoffEnvelope, handoff_view};
use crate::routes::workflow_lifecycle::build_authoring_catalog;
use crate::routes::{authenticate_and_gate, query_pairs};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 2 << 20;
const AUTHORING_MAX_OUTPUT_UNITS: i32 = 8_192;
const AUTHORING_MAX_OUTPUT_BYTES: usize = 256 * 1024;
const FREE_JSON_MAX_ATTEMPTS: usize = 2;
const MAX_REPAIR_ATTEMPTS: usize = 2;
const AUDIT_ISSUE_CODE_LIMIT: usize = 5;
const MAX_HANDOFF_ANSWER_CHARS: usize = 1000;
const MAX_HANDOFF_DRAFT_NAME: usize = 80;
const MAX_OPEN_HANDOFFS_PER_REQUESTER: i32 = 25;
const DECISION_STAGE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_EXPERIENCE_SOURCE_SCAN: usize = MAX_EXPERIENCE_CANDIDATES + 1;
const RETRY_NUDGE: &str = "\n\nYour previous reply was not a valid workflow. Return ONLY the JSON workflow object — no prose, no markdown fences.";

const AI_WRITE_VIEWER_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("ai.write"),
};
const HANDOFF_ANSWER_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("ai.write"),
};
const EXPERIENCE_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("workflows.write"),
};

const BRIEF_KEYS: &[&str] = &[
    "version",
    "objective",
    "trigger",
    "inputs",
    "expectedOutcome",
    "externalEffects",
    "approvals",
    "failurePolicy",
    "examples",
    "language",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExperienceMode {
    Off,
    Shadow,
    Review,
}

impl ExperienceMode {
    fn from_env() -> Self {
        match std::env::var("JANUSLY_AUTHORING_EXPERIENCE_MODE")
            .unwrap_or_default()
            .trim()
        {
            "shadow" => Self::Shadow,
            "review" => Self::Review,
            _ => Self::Off,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Shadow => "shadow",
            Self::Review => "review",
        }
    }
}

fn experience_enabled_env() -> bool {
    std::env::var("JANUSLY_AUTHORING_EXPERIENCE_ENABLED")
        .map(|v| v.trim() == "true")
        .unwrap_or(false)
}

fn experience_process_enabled() -> bool {
    experience_enabled_env() && std::env::var("JANUSLY_MEMORY_ENABLED").as_deref() == Ok("true")
}

fn is_person_mode(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::DevHeaders | Mode::Supabase | Mode::JanuslySession
    )
}

fn approval_actor_id(ctx: &AuthContext) -> String {
    if ctx.mode == Mode::ServiceToken {
        format!("service-token:{}", ctx.service_token_suffix)
    } else {
        ctx.user_id.clone()
    }
}

fn truncate_runes(s: &str, max_runes: usize) -> String {
    if s.chars().count() <= max_runes {
        return s.to_owned();
    }
    s.chars().take(max_runes).collect()
}

/* --------------------- Strict JSON Object Inspection ---------------------- */

// Lightweight top-level JSON object scanner that preserves exact raw member
// names and catches duplicate keys or trailing bytes (which serde_json's Map
// silently deduplicates).
fn scan_top_level_object_keys(raw: &[u8]) -> Result<Vec<(String, &[u8])>, ()> {
    let s = std::str::from_utf8(raw).map_err(|_| ())?;
    let bytes = s.as_bytes();
    let mut i = skip_ws(bytes, 0);
    if i >= bytes.len() || bytes[i] != b'{' {
        return Err(());
    }
    i += 1;
    let mut entries = Vec::new();
    i = skip_ws(bytes, i);
    if i < bytes.len() && bytes[i] == b'}' {
        i = skip_ws(bytes, i + 1);
        return if i == bytes.len() {
            Ok(entries)
        } else {
            Err(())
        };
    }
    loop {
        i = skip_ws(bytes, i);
        let (key, next_i) = parse_json_string(bytes, i)?;
        i = skip_ws(bytes, next_i);
        if i >= bytes.len() || bytes[i] != b':' {
            return Err(());
        }
        i = skip_ws(bytes, i + 1);
        let val_start = i;
        let val_end = skip_json_value(bytes, i)?;
        entries.push((key, &bytes[val_start..val_end]));
        i = skip_ws(bytes, val_end);
        if i >= bytes.len() {
            return Err(());
        }
        match bytes[i] {
            b',' => i += 1,
            b'}' => {
                i = skip_ws(bytes, i + 1);
                return if i == bytes.len() {
                    Ok(entries)
                } else {
                    Err(())
                };
            }
            _ => return Err(()),
        }
    }
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

fn parse_json_string(b: &[u8], start: usize) -> Result<(String, usize), ()> {
    if start >= b.len() || b[start] != b'"' {
        return Err(());
    }
    let mut i = start + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => {
                let slice = &b[start..=i];
                let parsed: String = serde_json::from_slice(slice).map_err(|_| ())?;
                return Ok((parsed, i + 1));
            }
            0..=0x1f => return Err(()),
            _ => i += 1,
        }
    }
    Err(())
}

fn skip_json_value(b: &[u8], start: usize) -> Result<usize, ()> {
    if start >= b.len() {
        return Err(());
    }
    match b[start] {
        b'"' => {
            let mut i = start + 1;
            while i < b.len() {
                match b[i] {
                    b'\\' => i += 2,
                    b'"' => return Ok(i + 1),
                    0..=0x1f => return Err(()),
                    _ => i += 1,
                }
            }
            Err(())
        }
        b'{' => {
            let mut i = skip_ws(b, start + 1);
            if i < b.len() && b[i] == b'}' {
                return Ok(i + 1);
            }
            loop {
                i = skip_ws(b, i);
                let (_, next_i) = parse_json_string(b, i)?;
                i = skip_ws(b, next_i);
                if i >= b.len() || b[i] != b':' {
                    return Err(());
                }
                i = skip_ws(b, i + 1);
                i = skip_json_value(b, i)?;
                i = skip_ws(b, i);
                if i >= b.len() {
                    return Err(());
                }
                match b[i] {
                    b',' => i += 1,
                    b'}' => return Ok(i + 1),
                    _ => return Err(()),
                }
            }
        }
        b'[' => {
            let mut i = skip_ws(b, start + 1);
            if i < b.len() && b[i] == b']' {
                return Ok(i + 1);
            }
            loop {
                i = skip_ws(b, i);
                i = skip_json_value(b, i)?;
                i = skip_ws(b, i);
                if i >= b.len() {
                    return Err(());
                }
                match b[i] {
                    b',' => i += 1,
                    b']' => return Ok(i + 1),
                    _ => return Err(()),
                }
            }
        }
        b't' => b
            .get(start..start + 4)
            .filter(|s| *s == b"true")
            .map(|_| start + 4)
            .ok_or(()),
        b'f' => b
            .get(start..start + 5)
            .filter(|s| *s == b"false")
            .map(|_| start + 5)
            .ok_or(()),
        b'n' => b
            .get(start..start + 4)
            .filter(|s| *s == b"null")
            .map(|_| start + 4)
            .ok_or(()),
        b'-' | b'0'..=b'9' => {
            let mut i = start;
            if b[i] == b'-' {
                i += 1;
            }
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i < b.len() && b[i] == b'.' {
                i += 1;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if i < b.len() && matches!(b[i], b'e' | b'E') {
                i += 1;
                if i < b.len() && matches!(b[i], b'+' | b'-') {
                    i += 1;
                }
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if serde_json::from_slice::<Value>(&b[start..i]).is_ok() {
                Ok(i)
            } else {
                Err(())
            }
        }
        _ => Err(()),
    }
}

fn is_json_null(raw: &[u8]) -> bool {
    raw.trim_ascii() == b"null"
}

fn decode_experience_object_raw(
    raw: &[u8],
    allowed_keys: &[&str],
) -> Result<HashMap<String, Vec<u8>>, ()> {
    if raw.len() > MAX_DECISION_REQUEST_BYTES + 512 {
        return Err(());
    }
    let entries = scan_top_level_object_keys(raw)?;
    let mut map = HashMap::with_capacity(entries.len());
    for (k, v) in entries {
        if !allowed_keys.contains(&k.as_str()) || map.contains_key(&k) || is_json_null(v) {
            return Err(());
        }
        map.insert(k, v.to_vec());
    }
    Ok(map)
}

fn validate_experience_proposal_member_names(raw: &[u8]) -> Result<(), ()> {
    let entries = scan_top_level_object_keys(raw)?;
    let mut seen: HashSet<&'static str> = HashSet::new();
    for (k, _) in entries {
        for &name in &["experienceEdits", "experienceReceipt"] {
            if k.eq_ignore_ascii_case(name) && (k != name || !seen.insert(name)) {
                return Err(());
            }
        }
    }
    Ok(())
}

fn valid_experience_wire_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.trim() == value
        && !value
            .chars()
            .any(|c| matches!(c, '\0' | '\r' | '\n' | '\t'))
}

fn decode_experience_edits(raw: Option<&[u8]>) -> Result<Vec<DescriptiveEdit>, ()> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    if raw.len() > 1024 || is_json_null(raw) {
        return Err(());
    }
    let entries: Vec<Box<serde_json::value::RawValue>> =
        serde_json::from_slice(raw).map_err(|_| ())?;
    if entries.len() > 1 {
        return Err(());
    }
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let entry_bytes = entry.get().as_bytes();
        let fields = decode_experience_object_raw(entry_bytes, &["field", "value"])?;
        let field: String = match fields.get("field") {
            Some(b) => serde_json::from_slice(b).map_err(|_| ())?,
            None => String::new(),
        };
        let value: String = match fields.get("value") {
            Some(b) => serde_json::from_slice(b).map_err(|_| ())?,
            None => String::new(),
        };
        if !valid_experience_wire_id(&field)
            || field.len() > 64
            || value.len() > 200
            || value.trim().is_empty()
            || value.contains('\0')
        {
            return Err(());
        }
        out.push(DescriptiveEdit { field, value });
    }
    Ok(out)
}

fn decode_experience_proposal_fields(
    edits_raw: Option<&[u8]>,
    receipt_raw: Option<&[u8]>,
) -> Result<(Vec<DescriptiveEdit>, Option<ExperienceWorkflowDecision>), ()> {
    let edits = decode_experience_edits(edits_raw)?;
    let Some(receipt_raw) = receipt_raw else {
        return Ok((edits, None));
    };
    if receipt_raw.len() > MAX_DECISION_RESULT_BYTES || is_json_null(receipt_raw) {
        return Err(());
    }
    const RECEIPT_KEYS: &[&str] = &[
        "provider",
        "mode",
        "reason",
        "policyVersion",
        "contextRevision",
        "catalogVersion",
        "source",
        "edits",
        "truncated",
        "outcomeEvidence",
        "draftId",
    ];
    let fields = decode_experience_object_raw(receipt_raw, RECEIPT_KEYS)?;
    for &key in RECEIPT_KEYS {
        if key != "edits" && !fields.contains_key(key) {
            return Err(());
        }
    }
    let source_bytes = fields.get("source").ok_or(())?;
    let source_fields = decode_experience_object_raw(
        source_bytes,
        &["candidateId", "workflowId", "versionId", "version"],
    )?;
    let candidate_id: String = source_fields
        .get("candidateId")
        .ok_or(())
        .and_then(|b| serde_json::from_slice(b).map_err(|_| ()))?;
    let workflow_id: String = source_fields
        .get("workflowId")
        .ok_or(())
        .and_then(|b| serde_json::from_slice(b).map_err(|_| ()))?;
    let version_id: String = source_fields
        .get("versionId")
        .ok_or(())
        .and_then(|b| serde_json::from_slice(b).map_err(|_| ()))?;
    let version: i32 = source_fields
        .get("version")
        .ok_or(())
        .and_then(|b| serde_json::from_slice(b).map_err(|_| ()))?;

    let mut receipt: ExperienceWorkflowDecision =
        serde_json::from_slice(receipt_raw).map_err(|_| ())?;
    if receipt.receipt.provider != "rules"
        || receipt.receipt.policy_version != AUTHORING_EXPERIENCE_POLICY_VERSION
        || receipt.outcome_evidence != "unknown"
        || receipt.receipt.truncated
        || !valid_experience_wire_id(&receipt.receipt.context_revision)
        || !valid_experience_wire_id(&receipt.receipt.catalog_version)
        || !valid_experience_wire_id(&receipt.draft_id)
    {
        return Err(());
    }
    let is_reuse = receipt.receipt.mode == "REUSE" && receipt.receipt.reason == "exact_match";
    let is_adapt =
        receipt.receipt.mode == "ADAPT" && receipt.receipt.reason == "descriptive_adaptation";
    if !is_reuse && !is_adapt {
        return Err(());
    }
    if !valid_experience_wire_id(&candidate_id)
        || !valid_experience_wire_id(&workflow_id)
        || !valid_experience_wire_id(&version_id)
        || version < 1
        || workflow_id == receipt.draft_id
    {
        return Err(());
    }
    receipt.receipt.source = Some(ExperienceReference {
        candidate_id,
        workflow_id,
        version_id,
        version,
    });
    receipt.receipt.edits = decode_experience_edits(fields.get("edits").map(Vec::as_slice))?;
    if (receipt.receipt.mode == "REUSE" && !receipt.receipt.edits.is_empty())
        || (receipt.receipt.mode == "ADAPT"
            && (receipt.receipt.edits.len() != 1
                || receipt.receipt.edits[0].field != "workflow_name"))
    {
        return Err(());
    }
    let canonical = serde_json::to_vec(&receipt).map_err(|_| ())?;
    if canonical.len() > MAX_DECISION_RESULT_BYTES {
        return Err(());
    }
    Ok((edits, Some(receipt)))
}

#[derive(Debug, Clone, Default)]
struct DecodedBriefWire {
    brief: IntentBrief,
    inputs_provided: bool,
    external_effects_provided: bool,
    approvals_provided: bool,
    examples_provided: bool,
}

fn decode_optional_intent_brief(raw: Option<&[u8]>) -> Result<DecodedBriefWire, ()> {
    let Some(raw) = raw else {
        return Ok(DecodedBriefWire::default());
    };
    if is_json_null(raw) {
        return Err(());
    }
    let entries = scan_top_level_object_keys(raw)?;
    let mut out = DecodedBriefWire::default();
    for (k, v) in entries {
        if !BRIEF_KEYS.contains(&k.as_str()) || is_json_null(v) {
            return Err(());
        }
        match k.as_str() {
            "version" => out.brief.version = serde_json::from_slice(v).map_err(|_| ())?,
            "objective" => out.brief.objective = serde_json::from_slice(v).map_err(|_| ())?,
            "trigger" => out.brief.trigger = serde_json::from_slice(v).map_err(|_| ())?,
            "inputs" => {
                out.brief.inputs = serde_json::from_slice(v).map_err(|_| ())?;
                out.inputs_provided = true;
            }
            "expectedOutcome" => {
                out.brief.expected_outcome = serde_json::from_slice(v).map_err(|_| ())?;
            }
            "externalEffects" => {
                out.brief.external_effects = serde_json::from_slice(v).map_err(|_| ())?;
                out.external_effects_provided = true;
            }
            "approvals" => {
                out.brief.approvals = serde_json::from_slice(v).map_err(|_| ())?;
                out.approvals_provided = true;
            }
            "failurePolicy" => {
                out.brief.failure_policy = serde_json::from_slice(v).map_err(|_| ())?;
            }
            "examples" => {
                out.brief.examples = serde_json::from_slice(v).map_err(|_| ())?;
                out.examples_provided = true;
            }
            "language" => out.brief.language = serde_json::from_slice(v).map_err(|_| ())?,
            _ => return Err(()),
        }
    }
    Ok(out)
}

fn decode_compile_brief_request(raw: &[u8]) -> Result<CompileBriefRequest, ()> {
    let entries = scan_top_level_object_keys(raw)?;
    let mut prompt = String::new();
    let mut brief_raw: Option<&[u8]> = None;
    for (k, v) in entries {
        if is_json_null(v) {
            return Err(());
        }
        match k.as_str() {
            "prompt" => prompt = serde_json::from_slice(v).map_err(|_| ())?,
            "brief" => brief_raw = Some(v),
            _ => return Err(()),
        }
    }
    let decoded = decode_optional_intent_brief(brief_raw)?;
    Ok(CompileBriefRequest {
        prompt,
        brief: decoded.brief,
        structured_effects_provided: decoded.external_effects_provided,
    })
}

#[derive(Debug, Clone)]
struct WorkflowProposalRequest {
    prompt: String,
    brief_wire: DecodedBriefWire,
    current_workflow: Option<Value>,
    catalog_version: String,
    model: String,
    experience_edits: Vec<DescriptiveEdit>,
    experience_receipt: Option<ExperienceWorkflowDecision>,
}

fn decode_workflow_proposal_request(raw: &[u8]) -> Result<WorkflowProposalRequest, ()> {
    validate_experience_proposal_member_names(raw)?;
    let entries = scan_top_level_object_keys(raw)?;
    let mut prompt = String::new();
    let mut catalog_version = String::new();
    let mut model = String::new();
    let mut brief_raw: Option<&[u8]> = None;
    let mut current_wf_raw: Option<&[u8]> = None;
    let mut edits_raw: Option<&[u8]> = None;
    let mut receipt_raw: Option<&[u8]> = None;

    for (k, v) in entries {
        if is_json_null(v) {
            return Err(());
        }
        match k.as_str() {
            "prompt" => prompt = serde_json::from_slice(v).map_err(|_| ())?,
            "catalogVersion" => catalog_version = serde_json::from_slice(v).map_err(|_| ())?,
            "model" => model = serde_json::from_slice(v).map_err(|_| ())?,
            "brief" => brief_raw = Some(v),
            "currentWorkflow" => current_wf_raw = Some(v),
            "experienceEdits" => edits_raw = Some(v),
            "experienceReceipt" => receipt_raw = Some(v),
            _ => return Err(()),
        }
    }
    let brief_wire = decode_optional_intent_brief(brief_raw)?;
    let (experience_edits, experience_receipt) =
        decode_experience_proposal_fields(edits_raw, receipt_raw)?;
    let current_workflow = match current_wf_raw {
        None => None,
        Some(cw_raw) => {
            let _ = scan_top_level_object_keys(cw_raw)?;
            let val: Value = serde_json::from_slice(cw_raw).map_err(|_| ())?;
            let obj = val.as_object().ok_or(())?;
            for field in ["nodes", "edges"] {
                let arr = obj.get(field).and_then(Value::as_array).ok_or(())?;
                if arr.iter().any(|e| !e.is_object()) {
                    return Err(());
                }
            }
            Some(val)
        }
    };
    Ok(WorkflowProposalRequest {
        prompt,
        brief_wire,
        current_workflow,
        catalog_version,
        model,
        experience_edits,
        experience_receipt,
    })
}

/* ------------------------------ Audit Helper ------------------------------ */

async fn write_audit(
    pool: &PgPool,
    ctx: &AuthContext,
    action: &str,
    target_type: Option<&str>,
    target_id: Option<&str>,
    metadata: &Value,
) {
    let id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &id,
            org_id: &ctx.org_id,
            user_id: actor,
            action,
            target_type,
            target_id,
            metadata,
        },
    )
    .await;
}

/* --------------------- Proposal Finalizer & Readiness --------------------- */

struct FinalizedAuthoringProposal {
    workflow_doc: Value,
    workflow: Option<Workflow>,
    bindings: BindingReport,
    parse_issues: Vec<DomainIssue>,
    mode: String,
    provider_guarded: bool,
    guard_reason: String,
}

fn binding_has_reason(report: &BindingReport, reason: &str) -> bool {
    report.missing.iter().any(|b| b.reason == reason)
}

fn canonical_workflow_value(wf: &Workflow) -> Option<Value> {
    let raw = canonical_workflow_document(wf).ok()?;
    let val: Value = serde_json::from_slice(&raw).ok()?;
    val.is_object().then_some(val)
}

fn finalize_authoring_proposal(
    prompt: &str,
    brief: &IntentBrief,
    catalog: &AuthoringCatalog,
    mut workflow_doc: Value,
    mode: &str,
) -> FinalizedAuthoringProposal {
    let (graph_bindings, mut workflow, mut parse_issues) =
        bind_workflow_json(catalog, &workflow_doc);
    let mut bindings = graph_bindings.clone();
    if let Some(ref wf) = workflow {
        bindings = bind_proposal(catalog, brief, Some(wf));
        if let Some(canonical) = canonical_workflow_value(wf) {
            workflow_doc = canonical;
        } else {
            parse_issues.push(DomainIssue {
                code: "invalid_contract".to_owned(),
                message: "workflow: canonicalization failed".to_owned(),
                node_id: None,
                edge_id: None,
            });
            workflow = None;
            bindings.complete = false;
        }
    }

    let mut guard_reason = String::new();
    if mode == "ai"
        && let Some(ref wf) = workflow
    {
        if workflow_contains_unsafe_provider_secret(wf) {
            guard_reason = "unsafe_provider_secret_material".to_owned();
        } else if has_unbound_capability_identity(&graph_bindings) {
            guard_reason = "unsafe_provider_capability_reference".to_owned();
        } else if binding_has_reason(&bindings, "proposed_effect_not_declared") {
            guard_reason = "unsafe_provider_effect_expansion".to_owned();
        }
    }

    if guard_reason.is_empty() {
        return FinalizedAuthoringProposal {
            workflow_doc,
            workflow,
            bindings,
            parse_issues,
            mode: mode.to_owned(),
            provider_guarded: false,
            guard_reason,
        };
    }

    let mut guarded = guarded_incomplete_workflow();
    if let Ok((compiled, _)) = compile_workflow_assurance_document(prompt, &guarded) {
        guarded = compiled;
    }
    let (mut guarded_bindings, mut guarded_wf, mut guarded_parse_issues) =
        bind_workflow_json(catalog, &guarded);
    if let Some(ref wf) = guarded_wf {
        guarded_bindings = bind_proposal(catalog, brief, Some(wf));
        if let Some(canonical) = canonical_workflow_value(wf) {
            guarded = canonical;
        } else {
            guarded_parse_issues.push(DomainIssue {
                code: "invalid_contract".to_owned(),
                message: "workflow: canonicalization failed".to_owned(),
                node_id: None,
                edge_id: None,
            });
            guarded_wf = None;
            guarded_bindings.complete = false;
        }
    }
    guarded_bindings.missing.push(Binding {
        kind: "provider_output".to_owned(),
        node_id: String::new(),
        field: "workflow".to_owned(),
        requested: String::new(),
        resolved_id: String::new(),
        alternatives: Vec::new(),
        reason: guard_reason.clone(),
    });
    guarded_bindings.complete = false;

    FinalizedAuthoringProposal {
        workflow_doc: guarded,
        workflow: guarded_wf,
        bindings: guarded_bindings,
        parse_issues: guarded_parse_issues,
        mode: "fallback".to_owned(),
        provider_guarded: true,
        guard_reason,
    }
}

#[derive(Debug, Clone, Serialize)]
struct ProposalReadiness {
    status: String,
    issues: Vec<ReadinessIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowProposal {
    workflow: Value,
    intent_contract: BTreeMap<String, String>,
    recovery_contract: Value,
    qualification: Value,
    assumptions: Vec<String>,
    risks: Vec<String>,
    readiness: ProposalReadiness,
    diff: ProposalDiff,
    authority_change: AuthorityChange,
    changes: ProposalChanges,
    applicable: bool,
}

fn proposal_workflow_readiness(
    workflow: &Workflow,
    parse_issues: &[DomainIssue],
) -> ProposalReadiness {
    let mut issues: Vec<ReadinessIssue> = Vec::with_capacity(parse_issues.len() + 8);
    for issue in parse_issues {
        issues.push(ReadinessIssue {
            code: issue.code.clone(),
            severity: "fail".to_owned(),
            message: issue.message.clone(),
            node_id: issue.node_id.clone(),
            edge_id: issue.edge_id.clone(),
            suggestion: None,
        });
    }
    if let Ok(raw) = serde_json::to_vec(workflow) {
        for issue in validate_generated_workflow(&raw) {
            issues.push(ReadinessIssue {
                code: issue.code,
                severity: "fail".to_owned(),
                message: issue.message,
                node_id: issue.node_id,
                edge_id: issue.edge_id,
                suggestion: None,
            });
        }
    }
    let readiness = check_workflow_readiness(workflow, &ReadinessOptions::default());
    issues.extend(readiness.issues);

    // Deduplicate preserving first occurrence, cap at 50
    let mut seen: HashSet<String> = HashSet::new();
    let mut deduped = Vec::with_capacity(issues.len());
    for issue in issues {
        let key = format!(
            "{}\0{}\0{}\0{}",
            issue.code,
            issue.node_id.as_deref().unwrap_or(""),
            issue.edge_id.as_deref().unwrap_or(""),
            issue.message
        );
        if seen.insert(key) {
            deduped.push(issue);
            if deduped.len() == 50 {
                break;
            }
        }
    }

    let mut status = "pass";
    for issue in &deduped {
        if issue.severity == "fail" {
            status = "fail";
            break;
        }
        if status == "pass" {
            status = "warn";
        }
    }
    ProposalReadiness {
        status: status.to_owned(),
        issues: deduped,
    }
}

fn proposal_signals(
    brief: &IntentBrief,
    bindings: &BindingReport,
    mode: &str,
    readiness: &ProposalReadiness,
    provider_guarded: bool,
) -> (Vec<String>, Vec<String>) {
    let mut assumptions = Vec::new();
    let mut risks = Vec::new();
    if brief.trigger == "manual" {
        assumptions.push("manual_trigger".to_owned());
    }
    if mode == "fallback" && !provider_guarded {
        assumptions.push("deterministic_template".to_owned());
    }
    if provider_guarded {
        risks.push("provider_output_guarded".to_owned());
    }
    if !bindings.missing.is_empty() {
        risks.push("missing_capability_binding".to_owned());
    }
    if !brief.external_effects.is_empty() && brief.approvals.is_empty() {
        risks.push("external_effect_without_declared_approval".to_owned());
    }
    match readiness.status.as_str() {
        "fail" => risks.push("readiness_blocked".to_owned()),
        "warn" => risks.push("readiness_warning".to_owned()),
        _ => {}
    }
    (assumptions, risks)
}

/* --------------------- Generation Ladder & Best-of-N ---------------------- */

#[derive(Default)]
struct GenerationMeta {
    model: String,
    provider: String,
    model_calls: i32,
    attempts: usize,
    repair_attempts: usize,
    candidate_count: usize,
    valid_candidates: usize,
    intent_contract_added: bool,
    recovery_contract_added: bool,
    failure_stage: String,
    validation_issue_codes: Vec<String>,
    repair_issue_codes: Vec<String>,
    validation_contract_fields: Vec<String>,
    repair_contract_fields: Vec<String>,
}

fn budget_exceeded_result(gate: &BudgetCheckResult) -> OpResult {
    let envelope = serde_json::to_value(gate).unwrap_or(Value::Null);
    OpResult::ok_status(
        StatusCode::PAYMENT_REQUIRED,
        &json!({
            "error": "budget_exceeded",
            "code": "budget_exceeded",
            "params": {
                "monthlyUsdSpent": gate.monthly_usd_spent,
                "monthlyUsdLimit": gate.monthly_usd_limit,
                "policy": gate.policy,
                "warningPercent": gate.warning_percent,
            },
            "budget": envelope,
        }),
    )
}

fn compiled_fallback_for_prompt(prompt: &str) -> (Value, AssuranceCompilation) {
    let template = deterministic_workflow(prompt, Utc::now(), None, None);
    if let Ok(raw) = serde_json::to_vec(&template)
        && let Ok((compiled_raw, meta)) = compile_workflow_assurance(prompt, &raw, false)
        && let Ok(doc) = serde_json::from_slice::<Value>(&compiled_raw)
        && doc.is_object()
    {
        return (doc, meta);
    }
    (template, AssuranceCompilation::default())
}

fn with_mode_envelope(doc: &Value, mode: &str, ai_error: &str) -> Value {
    let mut map = doc.as_object().cloned().unwrap_or_default();
    map.insert("mode".to_owned(), Value::String(mode.to_owned()));
    if !ai_error.is_empty() {
        map.insert("aiError".to_owned(), Value::String(ai_error.to_owned()));
    }
    Value::Object(map)
}

fn doc_string_field<'a>(doc: &'a Value, key: &str) -> &'a str {
    doc.get(key).and_then(Value::as_str).unwrap_or("")
}

fn generation_audit_metadata(meta: &GenerationMeta) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("mode".to_owned(), json!("ai"));
    m.insert("generationMode".to_owned(), json!("free_json"));
    m.insert("model".to_owned(), json!(meta.model));
    m.insert("provider".to_owned(), json!(meta.provider));
    m.insert("modelCallCount".to_owned(), json!(meta.model_calls));
    m.insert("attempts".to_owned(), json!(meta.attempts));
    m.insert("repairAttempts".to_owned(), json!(meta.repair_attempts));
    m.insert("candidateCount".to_owned(), json!(meta.candidate_count));
    m.insert("validCandidates".to_owned(), json!(meta.valid_candidates));
    m.insert(
        "intentContractAdded".to_owned(),
        json!(meta.intent_contract_added),
    );
    m.insert(
        "recoveryContractAdded".to_owned(),
        json!(meta.recovery_contract_added),
    );
    if !meta.repair_issue_codes.is_empty() {
        m.insert(
            "repairIssueCodes".to_owned(),
            json!(
                &meta.repair_issue_codes
                    [..meta.repair_issue_codes.len().min(AUDIT_ISSUE_CODE_LIMIT)]
            ),
        );
    }
    if !meta.repair_contract_fields.is_empty() {
        m.insert(
            "repairContractFields".to_owned(),
            json!(
                &meta.repair_contract_fields[..meta
                    .repair_contract_fields
                    .len()
                    .min(AUDIT_ISSUE_CODE_LIMIT)]
            ),
        );
    }
    m
}

fn fallback_generation_audit_metadata(
    meta: &GenerationMeta,
    ai_err: &AiError,
    compilation: &AssuranceCompilation,
) -> Value {
    let mut m = generation_audit_metadata(meta);
    m.insert("mode".to_owned(), json!("fallback"));
    m.insert("error".to_owned(), json!(ai_err.to_string()));
    m.insert(
        "intentContractAdded".to_owned(),
        json!(compilation.added_outputs),
    );
    m.insert(
        "recoveryContractAdded".to_owned(),
        json!(compilation.added_recovery_contract),
    );
    if !meta.failure_stage.is_empty() {
        m.insert("failureStage".to_owned(), json!(meta.failure_stage));
    }
    if !meta.validation_issue_codes.is_empty() {
        m.insert(
            "validationIssueCodes".to_owned(),
            json!(
                &meta.validation_issue_codes[..meta
                    .validation_issue_codes
                    .len()
                    .min(AUDIT_ISSUE_CODE_LIMIT)]
            ),
        );
    }
    if !meta.validation_contract_fields.is_empty() {
        m.insert(
            "validationContractFields".to_owned(),
            json!(
                &meta.validation_contract_fields[..meta
                    .validation_contract_fields
                    .len()
                    .min(AUDIT_ISSUE_CODE_LIMIT)]
            ),
        );
    }
    Value::Object(m)
}

async fn load_ai_guidance(pool: &PgPool, org_id: &str, workflow_id: &str) -> String {
    let cfg = load_org_config_map(pool, org_id).await;
    let org_guidance = cfg
        .get("ai.operatorGuidance")
        .and_then(|(v, _)| v.as_str())
        .unwrap_or("");
    let workflow_guidance = if !workflow_id.is_empty() {
        db_auth::get_workflow_ai_guidance(pool, org_id, workflow_id)
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
    } else {
        String::new()
    };
    compose_guidance_block(org_guidance, &workflow_guidance)
}

#[allow(clippy::too_many_arguments)]
async fn invoke_guarded_generation(
    state: &AppState,
    pool: &PgPool,
    client: &AnthropicClient,
    ctx: &AuthContext,
    system_prompt: &str,
    current_prompt: &str,
    model_hint: &str,
    rate_limit_per_min: i32,
    meta: &mut GenerationMeta,
) -> Result<GenerateTextResult, AiError> {
    if let Some(ref limiter) = state.limiter
        && rate_limit_per_min > 0
        && let Err(e) = limiter
            .enforce(
                &ctx.org_id,
                RateLimitOptions {
                    name: "ai",
                    max: rate_limit_per_min,
                    window: Duration::from_secs(60),
                },
            )
            .await
    {
        let mut err = AiError::simple("rate_limit", e.to_string());
        err.before_egress = true;
        return Err(err);
    }

    let input = GenerateTextInput {
        system: system_prompt.to_owned(),
        prompt: current_prompt.to_owned(),
        response_format: "json".to_owned(),
        model_hint: model_hint.to_owned(),
        cache_system_prompt: true,
        max_output_units: AUTHORING_MAX_OUTPUT_UNITS,
        context: CallContext {
            org_id: ctx.org_id.clone(),
            user_id: ctx.user_id.clone(),
            ..Default::default()
        },
    };
    let res =
        guarded_generate_text(pool, client, &ctx.user_id, "ai.workflow.generated", input).await;

    match res {
        Ok(result) => {
            meta.model_calls += 1;
            if let Some(trunc_err) = result.truncated_error(AUTHORING_MAX_OUTPUT_UNITS) {
                meta.failure_stage = "output_limit".to_owned();
                return Err(trunc_err);
            }
            if result.text.len() > AUTHORING_MAX_OUTPUT_BYTES {
                meta.failure_stage = "output_limit".to_owned();
                return Err(AiError::simple(
                    "invalid_output",
                    "model output exceeded the bounded workflow envelope",
                ));
            }
            Ok(result)
        }
        Err(ai_err) => {
            if !ai_err.before_egress && ai_err.class != "budget_blocked" {
                meta.model_calls += 1;
            }
            if ai_err.class == "truncated" {
                meta.failure_stage = "output_limit".to_owned();
            }
            Err(ai_err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn generate_free_json_with_system_data(
    state: &AppState,
    pool: &PgPool,
    client: &AnthropicClient,
    prompt: &str,
    model_hint: &str,
    ctx: &AuthContext,
    candidate_target: usize,
    system_data: &str,
    rate_limit_per_min: i32,
) -> (Option<Vec<u8>>, GenerationMeta, Option<AiError>) {
    let mut meta = GenerationMeta::default();
    let model_prompt = ai_safe_operator_text(prompt);
    let mut user_prompt = model_prompt.clone();

    let mut system_prompt = GENERATE_SYSTEM_PROMPT.clone();
    let guidance = load_ai_guidance(pool, &ctx.org_id, "").await;
    if !guidance.is_empty() {
        system_prompt.push_str("\n\n");
        system_prompt.push_str(&guidance);
    }
    if !system_data.is_empty() {
        system_prompt.push_str("\n\n");
        system_prompt.push_str(system_data);
    }

    let mut workflow_json: Option<Vec<u8>> = None;

    // Best-of-N sequential sampling so each call's usage row is visible to the next budget gate.
    if candidate_target > 1 {
        struct Candidate {
            raw: Vec<u8>,
            model: String,
            provider: String,
        }
        let mut parsed: Vec<Candidate> = Vec::with_capacity(candidate_target);
        meta.candidate_count = 0;
        let mut selection_err: Option<AiError> = None;
        for _ in 0..candidate_target {
            match invoke_guarded_generation(
                state,
                pool,
                client,
                ctx,
                &system_prompt,
                &model_prompt,
                model_hint,
                rate_limit_per_min,
                &mut meta,
            )
            .await
            {
                Ok(result) => {
                    meta.candidate_count += 1;
                    let Some(val) =
                        parse_json_value_bounded(&result.text, AUTHORING_MAX_OUTPUT_BYTES)
                    else {
                        continue;
                    };
                    let Ok(raw) = serde_json::to_vec(&val) else {
                        continue;
                    };
                    if !missing_prompt_template_references(prompt, &raw).is_empty() {
                        continue;
                    }
                    parsed.push(Candidate {
                        raw,
                        model: result.model,
                        provider: result.provider,
                    });
                }
                Err(ai_err) => {
                    if !ai_err.before_egress {
                        meta.candidate_count += 1;
                    }
                    if parsed.is_empty() {
                        selection_err = Some(ai_err);
                        break;
                    }
                    meta.failure_stage.clear();
                    break;
                }
            }
        }
        if !parsed.is_empty() {
            let mut best_score: Option<usize> = None;
            let mut best_index: Option<usize> = None;
            let mut valid_count = 0usize;
            for (idx, entry) in parsed.iter().enumerate() {
                if !validate_generated_workflow_candidate(&entry.raw).is_empty() {
                    continue;
                }
                valid_count += 1;
                if let Ok(wf) = parse_workflow(&entry.raw) {
                    let readiness = check_workflow_readiness(&wf, &ReadinessOptions::default());
                    let mut fails = 0usize;
                    let mut warns = 0usize;
                    for issue in &readiness.issues {
                        if issue.severity == "fail" {
                            fails += 1;
                        } else {
                            warns += 1;
                        }
                    }
                    let score = fails * 10 + warns;
                    if best_score.is_none_or(|b| score < b) {
                        best_score = Some(score);
                        best_index = Some(idx);
                    }
                }
            }
            let winner = &parsed[best_index.unwrap_or(0)];
            meta.model = winner.model.clone();
            meta.provider = winner.provider.clone();
            meta.valid_candidates = valid_count;
            workflow_json = Some(winner.raw.clone());
        } else if let Some(err) = selection_err {
            return (None, meta, Some(err));
        }
    }

    for attempt in 1..=FREE_JSON_MAX_ATTEMPTS {
        if workflow_json.is_some() {
            break;
        }
        meta.attempts = attempt;
        let result = match invoke_guarded_generation(
            state,
            pool,
            client,
            ctx,
            &system_prompt,
            &user_prompt,
            model_hint,
            rate_limit_per_min,
            &mut meta,
        )
        .await
        {
            Ok(r) => r,
            Err(err) => return (None, meta, Some(err)),
        };
        meta.model = result.model;
        meta.provider = result.provider;
        let Some(val) = parse_json_value_bounded(&result.text, AUTHORING_MAX_OUTPUT_BYTES) else {
            user_prompt = format!("{model_prompt}{RETRY_NUDGE}");
            continue;
        };
        let Ok(raw) = serde_json::to_vec(&val) else {
            user_prompt = format!("{model_prompt}{RETRY_NUDGE}");
            continue;
        };
        let missing = missing_prompt_template_references(prompt, &raw);
        if !missing.is_empty() {
            if attempt < FREE_JSON_MAX_ATTEMPTS {
                user_prompt = format!("{model_prompt}{}", reference_retry_nudge(&missing));
            }
            continue;
        }
        workflow_json = Some(raw);
        break;
    }

    let Some(mut workflow_raw) = workflow_json else {
        meta.failure_stage = "json_or_reference".to_owned();
        return (
            None,
            meta,
            Some(AiError::simple(
                "invalid_output",
                "model output was not a valid workflow JSON object",
            )),
        );
    };

    let mut issues = validate_generated_workflow_candidate(&workflow_raw);
    meta.repair_issue_codes = distinct_issue_codes(&issues);
    meta.repair_contract_fields = contract_issue_fields(&issues);
    for repair in 1..=MAX_REPAIR_ATTEMPTS {
        if issues.is_empty() {
            break;
        }
        meta.repair_attempts = repair;
        let repair_prompt = compose_repair_prompt(prompt, &workflow_raw, &issues);
        let result = match invoke_guarded_generation(
            state,
            pool,
            client,
            ctx,
            &system_prompt,
            &repair_prompt,
            model_hint,
            rate_limit_per_min,
            &mut meta,
        )
        .await
        {
            Ok(r) => r,
            Err(err) => return (None, meta, Some(err)),
        };
        meta.model = result.model;
        meta.provider = result.provider;
        let Some(val) = parse_json_value_bounded(&result.text, AUTHORING_MAX_OUTPUT_BYTES) else {
            continue;
        };
        let Ok(raw) = serde_json::to_vec(&val) else {
            continue;
        };
        if !missing_prompt_template_references(prompt, &raw).is_empty() {
            continue;
        }
        let repaired_issues = validate_generated_workflow_candidate(&raw);
        workflow_raw = raw;
        issues = repaired_issues;
    }

    if !issues.is_empty() {
        meta.failure_stage = "candidate_validation".to_owned();
        meta.validation_issue_codes = distinct_issue_codes(&issues);
        meta.validation_contract_fields = contract_issue_fields(&issues);
        return (
            None,
            meta,
            Some(AiError::simple(
                "invalid_output",
                format!(
                    "generated workflow failed validation: {}",
                    issue_summary(&issues)
                ),
            )),
        );
    }

    match compile_workflow_assurance(prompt, &workflow_raw, true) {
        Ok((compiled, compilation)) => {
            meta.intent_contract_added = compilation.added_outputs;
            meta.recovery_contract_added = compilation.added_recovery_contract;
            (Some(compiled), meta, None)
        }
        Err(msg) => {
            meta.failure_stage = "assurance_compilation".to_owned();
            (None, meta, Some(AiError::simple("invalid_output", msg)))
        }
    }
}

async fn generate_workflow_from_prompt(
    state: &AppState,
    pool: &PgPool,
    ctx: &AuthContext,
    prompt: &str,
    model: &str,
    catalog: &AuthoringCatalog,
    brief: &IntentBrief,
) -> Result<Value, OpResult> {
    let system_data = capability_prompt_block(catalog);
    let (client, settings) = resolve_ai_config(pool, &ctx.org_id).await;

    if settings.prompt_max_chars > 0 && prompt.chars().count() > settings.prompt_max_chars as usize
    {
        let mut params = Map::new();
        params.insert("maxChars".to_owned(), json!(settings.prompt_max_chars));
        return Err(OpResult::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "ai_prompt_too_long",
            "prompt exceeds {{maxChars}} characters",
            Some(params),
        ));
    }

    // High-impact PagerDuty action intent compiles deterministically before
    // provider budget/rate/calls so model variance cannot alter write authority.
    if let Some(recipe) = compile_pagerduty_workflow(prompt, Utc::now(), Some(catalog), Some(brief))
    {
        let Ok((document, compilation)) = compile_workflow_assurance_document(prompt, &recipe)
        else {
            return Err(OpResult::internal_error());
        };
        let target_id = doc_string_field(&document, "id");
        write_audit(
            pool,
            ctx,
            "ai.workflow.generated",
            Some("ai"),
            (!target_id.is_empty()).then_some(target_id),
            &json!({
                "mode": "fallback",
                "generationMode": "deterministic_recipe",
                "recipe": "pagerduty_on_call",
                "intentContractAdded": compilation.added_outputs,
                "recoveryContractAdded": compilation.added_recovery_contract,
            }),
        )
        .await;
        return Ok(with_mode_envelope(&document, "fallback", ""));
    }

    // Keyless $0 path: no aiError in wire response so evals recognize keyless runs.
    if !client.configured() {
        let (fallback, compilation) = compiled_fallback_for_prompt(prompt);
        let target_id = doc_string_field(&fallback, "id");
        write_audit(
            pool,
            ctx,
            "ai.workflow.generated",
            Some("ai"),
            (!target_id.is_empty()).then_some(target_id),
            &json!({
                "mode": "fallback",
                "error": "AI provider not configured",
                "generationMode": "free_json",
                "intentContractAdded": compilation.added_outputs,
                "recoveryContractAdded": compilation.added_recovery_contract,
            }),
        )
        .await;
        return Ok(with_mode_envelope(&fallback, "fallback", ""));
    }

    let gate = gate_budget(pool, &ctx.org_id, &ctx.user_id, "ai.workflow.generated").await;
    if !gate.allowed {
        return Err(budget_exceeded_result(&gate));
    }

    let cfg = load_org_config_map(pool, &ctx.org_id).await;
    let configured_n = cfg
        .get("ai.generationCandidates")
        .and_then(|(v, _)| v.as_f64())
        .unwrap_or(1.0)
        .clamp(1.0, 5.0) as usize;
    let mut candidate_target = configured_n;
    if configured_n > 1 && gate.monthly_usd_limit.is_some() && gate.warning_threshold_crossed {
        candidate_target = 1;
        write_audit(
            pool,
            ctx,
            "ai.generation.candidates_backoff",
            Some("ai"),
            None,
            &json!({
                "from": configured_n,
                "to": 1,
                "reason": "budget_warning_threshold",
            }),
        )
        .await;
    }

    let (workflow_raw, meta, ai_err) = generate_free_json_with_system_data(
        state,
        pool,
        &client,
        prompt,
        model,
        ctx,
        candidate_target,
        &system_data,
        settings.rate_limit_per_min,
    )
    .await;

    if let Some(err) = ai_err {
        if err.class == "budget_blocked" {
            let current_gate = check_org_budget(pool, &ctx.org_id).await;
            return Err(budget_exceeded_result(&current_gate));
        }
        if err.class == "rate_limit" && err.before_egress {
            return Err(OpResult::error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                err.to_string(),
                None,
            ));
        }
        let (fallback, compilation) = compiled_fallback_for_prompt(prompt);
        let target_id = doc_string_field(&fallback, "id");
        let audit_meta = fallback_generation_audit_metadata(&meta, &err, &compilation);
        write_audit(
            pool,
            ctx,
            "ai.workflow.generated",
            Some("ai"),
            (!target_id.is_empty()).then_some(target_id),
            &audit_meta,
        )
        .await;
        return Ok(with_mode_envelope(&fallback, "fallback", &err.to_string()));
    }

    let workflow_doc: Value = workflow_raw
        .as_deref()
        .and_then(|b| serde_json::from_slice(b).ok())
        .unwrap_or_else(|| Value::Object(Map::new()));
    let target_id = doc_string_field(&workflow_doc, "id");
    let audit_meta = Value::Object(generation_audit_metadata(&meta));
    write_audit(
        pool,
        ctx,
        "ai.workflow.generated",
        Some("ai"),
        (!target_id.is_empty()).then_some(target_id),
        &audit_meta,
    )
    .await;
    Ok(with_mode_envelope(&workflow_doc, "ai", ""))
}

/* --------------------- Authoring Experiences Registry --------------------- */

#[derive(Debug, Clone, Copy)]
enum ExperienceError {
    Disabled,
    BriefInvalid,
    SourceUnavailable,
    SourceIncompatible,
    Timeout,
    Internal,
}

fn experience_error_result(err: ExperienceError) -> OpResult {
    match err {
        ExperienceError::Disabled => OpResult::error(
            StatusCode::FORBIDDEN,
            "authoring_experience_disabled",
            "Authoring experience consent unavailable",
            None,
        ),
        ExperienceError::BriefInvalid => OpResult::error(
            StatusCode::BAD_REQUEST,
            "authoring_experience_invalid",
            "Invalid authoring experience request",
            None,
        ),
        ExperienceError::SourceUnavailable => OpResult::error(
            StatusCode::NOT_FOUND,
            "authoring_experience_source_unavailable",
            "Authoring experience source unavailable",
            None,
        ),
        ExperienceError::SourceIncompatible => OpResult::error(
            StatusCode::CONFLICT,
            "authoring_experience_source_incompatible",
            "Authoring experience source incompatible",
            None,
        ),
        ExperienceError::Timeout | ExperienceError::Internal => OpResult::internal_error(),
    }
}

async fn check_experience_permissions(state: &AppState, ctx: &AuthContext) -> Result<(), OpResult> {
    let Some(resolver) = state.auth.as_ref() else {
        return Err(OpResult::internal_error());
    };
    let resolved = resolver
        .resolve_member_role(&ctx.org_id, &ctx.user_id, ctx.mode)
        .await
        .map_err(|_| OpResult::internal_error())?;
    let perms = resolver
        .effective_permissions(&ctx.org_id, resolved.as_ref())
        .await
        .map_err(|_| OpResult::internal_error())?;
    if !perms.contains("ai.write") || !perms.contains("workflows.read") {
        return Err(OpResult::error(
            StatusCode::FORBIDDEN,
            "server_request_failed",
            "Forbidden: requires authoring and workflow read permissions",
            None,
        ));
    }
    Ok(())
}

async fn open_experience_consent_tx<'a>(
    pool: &'a PgPool,
    org_id: &str,
    resolving: bool,
    read_only: bool,
) -> Result<(sqlx::Transaction<'a, sqlx::Postgres>, i32), ExperienceError> {
    if !experience_process_enabled() {
        return Err(ExperienceError::Disabled);
    }
    if !valid_experience_id(org_id) {
        return Err(ExperienceError::BriefInvalid);
    }
    let mut tx = pool.begin().await.map_err(|_| ExperienceError::Internal)?;
    if read_only {
        sqlx::query("SET LOCAL synchronous_commit = off")
            .execute(&mut *tx)
            .await
            .map_err(|_| ExperienceError::Internal)?;
    }
    let rows = db_auth::lock_authoring_experience_consent_tx(&mut tx, org_id, resolving)
        .await
        .map_err(|_| ExperienceError::Internal)?;
    let mut values = HashMap::with_capacity(rows.len());
    for row in rows {
        values.insert(row.key, row.value_json.0);
    }
    let Some(days) = experience_consent_days(&values) else {
        return Err(ExperienceError::Disabled);
    };
    Ok((tx, days))
}

struct ExperienceSelection {
    request: DecisionRequest,
    receipt: DecisionReceipt,
}

async fn select_experience(
    pool: &PgPool,
    input: &DecisionRequest,
    catalog: &AuthoringCatalog,
    previous: Option<&DecisionReceipt>,
    draft_id: &str,
) -> Result<(ExperienceSelection, Option<Vec<u8>>), ExperienceError> {
    if !input.candidates.is_empty()
        || input.truncated
        || catalog.schema_version != CATALOG_SCHEMA_VERSION
        || catalog.version != input.catalog_version
    {
        return Err(ExperienceError::BriefInvalid);
    }
    let mut projection = input.clone();
    projection.as_of = Utc::now();
    projection.consent = false;
    if !validate_decision_request(&projection) {
        return Err(ExperienceError::BriefInvalid);
    }
    if let Some(prev) = previous {
        let Some(ref src) = prev.source else {
            return Err(ExperienceError::SourceUnavailable);
        };
        if prev.provider != "rules" || (prev.mode != "REUSE" && prev.mode != "ADAPT") {
            return Err(ExperienceError::SourceUnavailable);
        }
        if !valid_experience_id(draft_id) || draft_id == src.workflow_id {
            return Err(ExperienceError::SourceIncompatible);
        }
    }

    let (mut tx, _) =
        open_experience_consent_tx(pool, &input.organization_id, previous.is_some(), true).await?;
    projection.consent = true;
    let mut sources: Vec<(ExperienceCandidate, Vec<u8>)> = Vec::new();
    if projection.complete
        && !projection.canonical_recipe
        && supported_descriptive_edits(&projection.edits)
        && let Some(key) = canonical_experience_key(&projection.brief)
    {
        let rows = db_auth::find_authoring_experience_candidates_tx(
            &mut tx,
            &projection.organization_id,
            &key,
            projection.as_of,
            (MAX_EXPERIENCE_SOURCE_SCAN + 1) as i64,
        )
        .await
        .map_err(|_| ExperienceError::Internal)?;
        projection.truncated = rows.len() > MAX_EXPERIENCE_SOURCE_SCAN;
        for row in rows.into_iter().take(MAX_EXPERIENCE_SOURCE_SCAN) {
            let Some(version_created_at) = row.version_created_at else {
                continue;
            };
            let dag_bytes = row.dag_json.0.get().as_bytes();
            if row.version < 1
                || compatible_experience_source(
                    catalog,
                    &projection.brief,
                    &row.workflow_id,
                    dag_bytes,
                )
                .is_none()
            {
                continue;
            }
            let candidate = ExperienceCandidate {
                id: row.id,
                organization_id: row.org_id,
                workflow_id: row.workflow_id,
                version_id: row.workflow_version_id,
                version: row.version,
                brief_key: row.brief_key,
                policy_version: row.policy_version,
                registered_at: row.registered_at,
                version_created_at,
                retain_until: row.retain_until,
                revoked_at: row.revoked_at,
                deleted: false,
                readable: true,
                compatible: true,
            };
            if previous.is_some() {
                sources.push((candidate.clone(), dag_bytes.to_vec()));
            }
            projection.candidates.push(candidate);
        }
        if projection.candidates.len() > MAX_EXPERIENCE_CANDIDATES {
            projection.truncated = true;
            projection.candidates.truncate(MAX_EXPERIENCE_CANDIDATES);
        }
        if !validate_decision_request(&projection) {
            projection.candidates.clear();
            sources.clear();
            projection.truncated = true;
        }
    }

    let receipt = propose_rules_decision(&projection).ok_or(ExperienceError::SourceUnavailable)?;
    let recheck = |proj: &DecisionRequest,
                   expected: &DecisionReceipt|
     -> Result<(), ExperienceError> {
        let mut check = proj.clone();
        check.as_of = Utc::now();
        let final_r = propose_rules_decision(&check).ok_or(ExperienceError::SourceUnavailable)?;
        if !same_decision_receipt(&final_r, expected) {
            return Err(ExperienceError::SourceUnavailable);
        }
        Ok(())
    };
    if previous.is_none() && receipt.source.is_some() {
        recheck(&projection, &receipt)?;
    }

    let mut draft: Option<Vec<u8>> = None;
    if let Some(prev) = previous {
        if !same_decision_receipt(prev, &receipt) {
            return Err(ExperienceError::SourceUnavailable);
        }
        let target_cid = receipt
            .source
            .as_ref()
            .map(|s| s.candidate_id.as_str())
            .unwrap_or("");
        let Some((cand, doc_bytes)) = sources.iter().find(|(c, _)| c.id == target_cid) else {
            return Err(ExperienceError::SourceUnavailable);
        };
        let copied =
            copy_experience_proposal(&projection, &receipt, cand, doc_bytes, draft_id, catalog)
                .map_err(|code| match code {
                    "unavailable" => ExperienceError::SourceUnavailable,
                    _ => ExperienceError::SourceIncompatible,
                })?;
        recheck(&projection, &receipt)?;
        draft = Some(copied);
    }

    tx.commit().await.map_err(|_| ExperienceError::Internal)?;
    Ok((
        ExperienceSelection {
            request: projection,
            receipt,
        },
        draft,
    ))
}

#[derive(Default)]
struct ExperienceProposalAttempt {
    wire: Option<Value>,
    decision: Option<ExperienceWorkflowDecision>,
    failure: Option<OpResult>,
    guard_reason: String,
}

fn guarded_experience_attempt(reason: &str) -> ExperienceProposalAttempt {
    let mut wire = guarded_incomplete_workflow();
    if let Some(m) = wire.as_object_mut() {
        m.insert("mode".to_owned(), json!("fallback"));
    }
    ExperienceProposalAttempt {
        wire: Some(wire),
        decision: None,
        failure: None,
        guard_reason: reason.to_owned(),
    }
}

fn experience_context_revision(
    ctx: &AuthContext,
    request: &WorkflowProposalRequest,
    brief: &IntentBrief,
    catalog_version: &str,
) -> String {
    let comparison = request.current_workflow.as_ref().map(|cw| {
        if let Some(obj) = cw.as_object()
            && obj.contains_key("ui")
        {
            let mut cloned = obj.clone();
            cloned.remove("ui");
            Value::Object(cloned)
        } else {
            cw.clone()
        }
    });
    let payload = json!({
        "OrganizationID": ctx.org_id,
        "UserID": ctx.user_id,
        "CatalogVersion": catalog_version,
        "Brief": brief,
        "Edits": if request.experience_edits.is_empty() { Value::Null } else { json!(request.experience_edits) },
        "CurrentWorkflow": comparison,
    });
    let raw = serde_json::to_vec(&payload).unwrap_or_default();
    hex::encode(Sha256::digest(&raw))
}

async fn audit_experience_decision(
    pool: &PgPool,
    ctx: &AuthContext,
    mode: ExperienceMode,
    receipt: Option<&DecisionReceipt>,
    reason: &str,
) {
    let mut metadata = Map::new();
    metadata.insert("stage".to_owned(), json!(mode.as_str()));
    metadata.insert(
        "policyVersion".to_owned(),
        json!(AUTHORING_EXPERIENCE_POLICY_VERSION),
    );
    metadata.insert("decisionModelCallCount".to_owned(), json!(0));
    metadata.insert("outcomeEvidence".to_owned(), json!("unknown"));
    match receipt {
        None => {
            metadata.insert("decisionMode".to_owned(), json!("unavailable"));
            metadata.insert("reason".to_owned(), json!(reason));
        }
        Some(r) => {
            metadata.insert("decisionMode".to_owned(), json!(r.mode));
            metadata.insert("reason".to_owned(), json!(r.reason));
            metadata.insert("truncated".to_owned(), json!(r.truncated));
            metadata.insert(
                "wouldRequestGeneration".to_owned(),
                json!(r.mode == "GENERATE" && r.reason == "no_exact_match"),
            );
            metadata.insert(
                "canonicalRecipeRequested".to_owned(),
                json!(r.mode == "GENERATE" && r.reason == "canonical_recipe"),
            );
        }
    }
    write_audit(
        pool,
        ctx,
        "authoring.experience.decision",
        Some("authoring_experience"),
        None,
        &Value::Object(metadata),
    )
    .await;
}

async fn experience_attempt_error(
    pool: &PgPool,
    ctx: &AuthContext,
    mode: ExperienceMode,
    request: &WorkflowProposalRequest,
    err: ExperienceError,
) -> ExperienceProposalAttempt {
    let reason = match err {
        ExperienceError::Timeout => "authoring_experience_timeout",
        ExperienceError::SourceUnavailable | ExperienceError::SourceIncompatible => {
            "authoring_experience_source_changed"
        }
        ExperienceError::Disabled => {
            if request.experience_receipt.is_none() {
                return ExperienceProposalAttempt::default();
            }
            return ExperienceProposalAttempt {
                failure: Some(experience_error_result(ExperienceError::Disabled)),
                ..Default::default()
            };
        }
        ExperienceError::BriefInvalid | ExperienceError::Internal => {
            "authoring_experience_unavailable"
        }
    };
    audit_experience_decision(pool, ctx, mode, None, reason).await;
    if mode == ExperienceMode::Shadow {
        return ExperienceProposalAttempt::default();
    }
    if request.experience_receipt.is_none()
        && matches!(
            reason,
            "authoring_experience_timeout" | "authoring_experience_unavailable"
        )
    {
        return ExperienceProposalAttempt::default();
    }
    guarded_experience_attempt(reason)
}

async fn experience_proposal(
    state: &AppState,
    pool: &PgPool,
    ctx: &AuthContext,
    request: &WorkflowProposalRequest,
    compiled: &BriefCompilation,
    catalog: &AuthoringCatalog,
    prompt: &str,
) -> ExperienceProposalAttempt {
    let enabled = experience_enabled_env();
    let mode = ExperienceMode::from_env();
    if request.experience_receipt.is_some() && (mode != ExperienceMode::Review || !enabled) {
        return ExperienceProposalAttempt {
            failure: Some(experience_error_result(ExperienceError::Disabled)),
            ..Default::default()
        };
    }
    if !enabled || mode == ExperienceMode::Off {
        return ExperienceProposalAttempt::default();
    }
    if let Err(denied) = check_experience_permissions(state, ctx).await {
        if request.experience_receipt.is_some() {
            return ExperienceProposalAttempt {
                failure: Some(denied),
                ..Default::default()
            };
        }
        return ExperienceProposalAttempt::default();
    }
    if let Some(ref receipt) = request.experience_receipt
        && (receipt.receipt.catalog_version != catalog.version
            || (!request.catalog_version.is_empty() && request.catalog_version != catalog.version))
    {
        return experience_attempt_error(
            pool,
            ctx,
            mode,
            request,
            ExperienceError::SourceUnavailable,
        )
        .await;
    }

    let input = DecisionRequest {
        organization_id: ctx.org_id.clone(),
        context_revision: experience_context_revision(
            ctx,
            request,
            &compiled.brief,
            &catalog.version,
        ),
        catalog_version: catalog.version.clone(),
        as_of: Utc::now(),
        brief: compiled.brief.clone(),
        complete: compiled.complete,
        canonical_recipe: is_canonical_pagerduty(prompt, Some(&compiled.brief)),
        consent: false,
        candidates: Vec::new(),
        truncated: false,
        edits: request.experience_edits.clone(),
    };

    let selection = match tokio::time::timeout(
        DECISION_STAGE_TIMEOUT,
        select_experience(pool, &input, catalog, None, ""),
    )
    .await
    {
        Ok(Ok((sel, _))) => sel,
        Ok(Err(err)) => return experience_attempt_error(pool, ctx, mode, request, err).await,
        Err(_) => {
            return experience_attempt_error(pool, ctx, mode, request, ExperienceError::Timeout)
                .await;
        }
    };

    let verified = propose_rules_decision(&selection.request);
    let proj = &selection.request;
    let valid_proj = verified
        .as_ref()
        .is_some_and(|v| same_decision_receipt(v, &selection.receipt))
        && proj.organization_id == input.organization_id
        && proj.context_revision == input.context_revision
        && proj.catalog_version == input.catalog_version
        && proj.complete == input.complete
        && proj.canonical_recipe == input.canonical_recipe
        && proj.consent
        && proj.brief == input.brief
        && proj.edits == input.edits;
    if !valid_proj {
        return experience_attempt_error(
            pool,
            ctx,
            mode,
            request,
            ExperienceError::SourceUnavailable,
        )
        .await;
    }

    let receipt = selection.receipt;
    if mode == ExperienceMode::Shadow {
        audit_experience_decision(pool, ctx, mode, Some(&receipt), "").await;
        return ExperienceProposalAttempt::default();
    }
    if let Some(ref prev) = request.experience_receipt
        && !same_decision_receipt(&prev.receipt, &receipt)
    {
        return experience_attempt_error(
            pool,
            ctx,
            mode,
            request,
            ExperienceError::SourceUnavailable,
        )
        .await;
    }

    let mut decision = ExperienceWorkflowDecision {
        receipt: receipt.clone(),
        outcome_evidence: "unknown".to_owned(),
        draft_id: String::new(),
    };
    let mut attempt = ExperienceProposalAttempt::default();

    match receipt.mode.as_str() {
        "REUSE" | "ADAPT" => {
            decision.draft_id = request
                .experience_receipt
                .as_ref()
                .map(|r| r.draft_id.clone())
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let draft_bytes = match tokio::time::timeout(
                DECISION_STAGE_TIMEOUT,
                select_experience(pool, &input, catalog, Some(&receipt), &decision.draft_id),
            )
            .await
            {
                Ok(Ok((_, Some(bytes)))) => bytes,
                Ok(Ok((_, None))) => {
                    return experience_attempt_error(
                        pool,
                        ctx,
                        mode,
                        request,
                        ExperienceError::SourceUnavailable,
                    )
                    .await;
                }
                Ok(Err(err)) => {
                    return experience_attempt_error(pool, ctx, mode, request, err).await;
                }
                Err(_) => {
                    return experience_attempt_error(
                        pool,
                        ctx,
                        mode,
                        request,
                        ExperienceError::Timeout,
                    )
                    .await;
                }
            };
            if draft_bytes.len() > MAX_EXPERIENCE_SOURCE_BYTES {
                return experience_attempt_error(
                    pool,
                    ctx,
                    mode,
                    request,
                    ExperienceError::SourceIncompatible,
                )
                .await;
            }
            let Ok(mut wire) = serde_json::from_slice::<Value>(&draft_bytes) else {
                return experience_attempt_error(
                    pool,
                    ctx,
                    mode,
                    request,
                    ExperienceError::SourceIncompatible,
                )
                .await;
            };
            let Some(obj) = wire.as_object_mut() else {
                return experience_attempt_error(
                    pool,
                    ctx,
                    mode,
                    request,
                    ExperienceError::SourceIncompatible,
                )
                .await;
            };
            obj.insert("mode".to_owned(), json!("fallback"));
            attempt.wire = Some(wire);
            attempt.decision = Some(decision);
        }
        "ESCALATE" => {
            attempt = guarded_experience_attempt("authoring_experience_review_required");
            attempt.decision = Some(decision);
        }
        _ => {
            attempt.decision = Some(decision);
        }
    }

    audit_experience_decision(pool, ctx, mode, Some(&receipt), "").await;
    attempt
}

/* ------------------------------- Handoffs --------------------------------- */

// Matches Go's handoffContext JSON layout byte-for-byte (including nil slice
// serialization as JSON null) so context_digest deduplicates identically across
// Go and Rust.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HandoffBriefWire {
    #[serde(default)]
    version: String,
    #[serde(default)]
    objective: String,
    #[serde(default)]
    trigger: String,
    #[serde(default)]
    inputs: Option<Vec<String>>,
    #[serde(default)]
    expected_outcome: String,
    #[serde(default)]
    external_effects: Option<Vec<String>>,
    #[serde(default)]
    approvals: Option<Vec<String>>,
    #[serde(default)]
    failure_policy: String,
    #[serde(default)]
    examples: Option<Vec<String>>,
    #[serde(default)]
    language: String,
}

impl From<&DecodedBriefWire> for HandoffBriefWire {
    fn from(w: &DecodedBriefWire) -> Self {
        Self {
            version: w.brief.version.clone(),
            objective: w.brief.objective.clone(),
            trigger: w.brief.trigger.clone(),
            inputs: w.inputs_provided.then(|| w.brief.inputs.clone()),
            expected_outcome: w.brief.expected_outcome.clone(),
            external_effects: w
                .external_effects_provided
                .then(|| w.brief.external_effects.clone()),
            approvals: w.approvals_provided.then(|| w.brief.approvals.clone()),
            failure_policy: w.brief.failure_policy.clone(),
            examples: w.examples_provided.then(|| w.brief.examples.clone()),
            language: w.brief.language.clone(),
        }
    }
}

impl HandoffBriefWire {
    fn to_decoded(&self) -> DecodedBriefWire {
        DecodedBriefWire {
            brief: IntentBrief {
                version: self.version.clone(),
                objective: self.objective.clone(),
                trigger: self.trigger.clone(),
                inputs: self.inputs.clone().unwrap_or_default(),
                expected_outcome: self.expected_outcome.clone(),
                external_effects: self.external_effects.clone().unwrap_or_default(),
                approvals: self.approvals.clone().unwrap_or_default(),
                failure_policy: self.failure_policy.clone(),
                examples: self.examples.clone().unwrap_or_default(),
                language: self.language.clone(),
            },
            inputs_provided: self.inputs.is_some(),
            external_effects_provided: self.external_effects.is_some(),
            approvals_provided: self.approvals.is_some(),
            examples_provided: self.examples.is_some(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HandoffContext {
    prompt: String,
    brief: HandoffBriefWire,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_workflow: Option<Value>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    catalog_version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    model: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    experience_edits: Vec<DescriptiveEdit>,
    #[serde(default)]
    answers: Vec<String>,
    #[serde(default)]
    questions: Option<Vec<String>>,
}

impl HandoffContext {
    fn combined_prompt(&self) -> String {
        let base = self.prompt.trim();
        if self.answers.is_empty() {
            return base.to_owned();
        }
        let lines: Vec<String> = self
            .answers
            .iter()
            .enumerate()
            .map(|(i, a)| format!("Clarification {}: {a}", i + 1))
            .collect();
        format!("{base}\n\n{}", lines.join("\n"))
    }

    fn digest(&self) -> Result<String, serde_json::Error> {
        let mut copy = self.clone();
        copy.questions = None;
        let raw = serde_json::to_vec(&copy)?;
        Ok(hex::encode(Sha256::digest(&raw)))
    }

    fn to_request(&self) -> WorkflowProposalRequest {
        WorkflowProposalRequest {
            prompt: self.combined_prompt(),
            brief_wire: self.brief.to_decoded(),
            current_workflow: self.current_workflow.clone(),
            catalog_version: self.catalog_version.clone(),
            model: self.model.clone(),
            experience_edits: self.experience_edits.clone(),
            experience_receipt: None,
        }
    }
}

enum OpenHandoffError {
    Busy,
    Limit,
    Db,
}

#[allow(clippy::too_many_arguments)]
async fn open_handoff_tx(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    requester: &str,
    draft: &HandoffContext,
    workflow_id: Option<&str>,
    draft_name: Option<&str>,
    limited: bool,
) -> Result<HandoffRow, OpenHandoffError> {
    let digest = draft.digest().map_err(|_| OpenHandoffError::Db)?;
    if let Some(existing) =
        db_auth::get_open_handoff_by_context_tx(conn, &ctx.org_id, requester, &digest)
            .await
            .map_err(|_| OpenHandoffError::Db)?
    {
        return Ok(existing);
    }
    if limited {
        let lock_key = format!("handoffs:{}:{requester}", ctx.org_id);
        let locked = db_auth::try_advisory_xact_lock_tx(conn, &lock_key)
            .await
            .map_err(|_| OpenHandoffError::Db)?;
        if !locked {
            return Err(OpenHandoffError::Busy);
        }
        let open = db_auth::count_open_handoffs_by_requester_tx(conn, &ctx.org_id, requester)
            .await
            .map_err(|_| OpenHandoffError::Db)?;
        if open >= MAX_OPEN_HANDOFFS_PER_REQUESTER {
            return Err(OpenHandoffError::Limit);
        }
    }

    let draft_val = serde_json::to_value(draft).map_err(|_| OpenHandoffError::Db)?;
    let first_question = draft
        .questions
        .as_deref()
        .and_then(|q| q.first())
        .map(|s| truncate_runes(s, 300))
        .unwrap_or_default();
    let new_id = Uuid::new_v4().to_string();
    let inserted = db_auth::insert_handoff_tx(
        conn,
        NewHandoff {
            id: &new_id,
            org_id: &ctx.org_id,
            kind: "authoring_question",
            from_actor: "janusly:ai",
            requested_by: requester,
            question: &first_question,
            context: &draft_val,
            context_digest: &digest,
            workflow_id,
            draft_name,
        },
    )
    .await
    .map_err(|_| OpenHandoffError::Db)?;

    let Some(row) = inserted else {
        return db_auth::get_open_handoff_by_context_tx(conn, &ctx.org_id, requester, &digest)
            .await
            .map_err(|_| OpenHandoffError::Db)?
            .ok_or(OpenHandoffError::Db);
    };

    let mut meta = Map::new();
    meta.insert("kind".to_owned(), json!(row.kind));
    meta.insert("requestedBy".to_owned(), json!(requester));
    meta.insert("answers".to_owned(), json!(draft.answers.len()));
    if let Some(wf_id) = workflow_id {
        meta.insert("workflowId".to_owned(), json!(wf_id));
    }
    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    insert_audit_log_row_tx(
        conn,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "handoff.created",
            target_type: Some("handoff"),
            target_id: Some(&row.id),
            metadata: &Value::Object(meta),
        },
    )
    .await
    .map_err(|_| OpenHandoffError::Db)?;

    Ok(row)
}

fn draft_label(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(truncate_runes(trimmed, MAX_HANDOFF_DRAFT_NAME))
    }
}

async fn resolve_handoff_draft(
    pool: &PgPool,
    org_id: &str,
    current: Option<&Value>,
    brief: &IntentBrief,
) -> (Option<String>, Option<String>) {
    if let Some(id) = current
        .and_then(|c| c.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        && let Ok(Some((wf_id, wf_name))) = db_auth::get_workflow_id_name(pool, org_id, id).await
    {
        return (Some(wf_id), draft_label(&wf_name));
    }
    if let Some(name) = current
        .and_then(|c| c.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return (None, draft_label(name));
    }
    let first_line = brief.objective.split('\n').next().unwrap_or("");
    (None, draft_label(first_line))
}

fn brief_incomplete_result() -> OpResult {
    let mut params = Map::new();
    params.insert("clarifyingQuestions".to_owned(), json!([]));
    OpResult::error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "authoring_brief_incomplete",
        "Workflow intent requires clarification before proposal generation",
        Some(params),
    )
}

fn handoff_answer_invalid(limit: usize) -> OpResult {
    let mut params = Map::new();
    params.insert("max".to_owned(), json!(limit));
    OpResult::error(
        StatusCode::BAD_REQUEST,
        "handoff_answer_invalid",
        "The answer must be 1 to {{max}} characters",
        Some(params),
    )
}

fn handoff_already_answered() -> OpResult {
    OpResult::error(
        StatusCode::CONFLICT,
        "handoff_answered",
        "Someone already answered this question",
        None,
    )
}

async fn hand_off_authoring_question(
    pool: &PgPool,
    ctx: &AuthContext,
    request: &WorkflowProposalRequest,
    compiled: &BriefCompilation,
) -> OpResult {
    if compiled.clarifying_questions.is_empty() {
        return brief_incomplete_result();
    }
    let draft = HandoffContext {
        prompt: request.prompt.clone(),
        brief: HandoffBriefWire::from(&request.brief_wire),
        current_workflow: request.current_workflow.clone(),
        catalog_version: request.catalog_version.clone(),
        model: request.model.clone(),
        experience_edits: request.experience_edits.clone(),
        answers: Vec::new(),
        questions: Some(compiled.clarifying_questions.clone()),
    };
    let Ok(raw) = serde_json::to_vec(&draft) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "authoring_proposal_invalid",
            "Invalid workflow proposal request",
            None,
        );
    };
    if raw.windows(6).any(|w| w == b"\\u0000") {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "authoring_proposal_invalid",
            "Invalid workflow proposal request",
            None,
        );
    }
    let (workflow_id, draft_name) = resolve_handoff_draft(
        pool,
        &ctx.org_id,
        request.current_workflow.as_ref(),
        &compiled.brief,
    )
    .await;
    let requester = approval_actor_id(ctx);

    let Ok(mut tx) = pool.begin().await else {
        return OpResult::internal_error();
    };
    let row = match open_handoff_tx(
        &mut tx,
        ctx,
        &requester,
        &draft,
        workflow_id.as_deref(),
        draft_name.as_deref(),
        true,
    )
    .await
    {
        Ok(r) => r,
        Err(OpenHandoffError::Busy) => {
            return OpResult::error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Another request from you is opening a question; try again",
                None,
            );
        }
        Err(OpenHandoffError::Limit) => {
            let mut params = Map::new();
            params.insert("limit".to_owned(), json!(MAX_OPEN_HANDOFFS_PER_REQUESTER));
            return OpResult::error(
                StatusCode::TOO_MANY_REQUESTS,
                "handoff_limit",
                "Too many questions are waiting for an answer; answer one before asking again",
                Some(params),
            );
        }
        Err(OpenHandoffError::Db) => return OpResult::internal_error(),
    };
    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }
    OpResult::ok_status(
        StatusCode::ACCEPTED,
        &HandoffEnvelope {
            handoff: handoff_view(row),
        },
    )
}

/* --------------------- Shared Proposal Builder ---------------------------- */

async fn build_workflow_proposal(
    state: &AppState,
    pool: &PgPool,
    ctx: &AuthContext,
    request: &WorkflowProposalRequest,
    compiled: &BriefCompilation,
) -> Result<Value, OpResult> {
    let catalog = build_authoring_catalog(pool, &ctx.org_id).await;
    let proposal_prompt = proposal_generation_prompt(compiled, &request.prompt);
    let catalog_changed =
        !request.catalog_version.is_empty() && request.catalog_version != catalog.version;

    let mut wire_opt: Option<Value> = None;
    let mut experience = ExperienceProposalAttempt::default();

    if !catalog_changed || request.experience_receipt.is_some() {
        experience = experience_proposal(
            state,
            pool,
            ctx,
            request,
            compiled,
            &catalog,
            &proposal_prompt,
        )
        .await;
        if let Some(failure) = experience.failure {
            return Err(failure);
        }
        if !catalog_changed {
            wire_opt = experience.wire;
        }
    }

    let wire = if catalog_changed {
        let mut wf_doc = guarded_incomplete_workflow();
        if let Ok((guarded, _)) = compile_workflow_assurance_document(&proposal_prompt, &wf_doc) {
            wf_doc = guarded;
        }
        with_mode_envelope(&wf_doc, "fallback", "")
    } else if let Some(w) = wire_opt {
        w
    } else {
        generate_workflow_from_prompt(
            state,
            pool,
            ctx,
            &proposal_prompt,
            &request.model,
            &catalog,
            &compiled.brief,
        )
        .await?
    };

    let Some(mut wire_map) = wire.as_object().cloned() else {
        return Err(OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "authoring_proposal_invalid",
            "Generated proposal has an invalid envelope",
            None,
        ));
    };
    let mode_raw = wire_map
        .remove("mode")
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let ai_error = wire_map
        .remove("aiError")
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let bon_backoff = wire_map.remove("bonBackoff");

    let mut finalized = finalize_authoring_proposal(
        &proposal_prompt,
        &compiled.brief,
        &catalog,
        Value::Object(wire_map),
        &mode_raw,
    );
    if finalized.provider_guarded {
        let target_id = doc_string_field(&finalized.workflow_doc, "id");
        write_audit(
            pool,
            ctx,
            "ai.workflow.proposal_guarded",
            Some("ai"),
            (!target_id.is_empty()).then_some(target_id),
            &json!({
                "surface": "workflow_proposal",
                "catalogVersion": finalized.bindings.catalog_version,
                "reason": finalized.guard_reason,
            }),
        )
        .await;
    }

    if catalog_changed {
        finalized.bindings.missing.push(Binding {
            kind: "catalog_version".to_owned(),
            node_id: String::new(),
            field: "catalogVersion".to_owned(),
            requested: request.catalog_version.clone(),
            resolved_id: catalog.version.clone(),
            alternatives: Vec::new(),
            reason: "capability_catalog_changed".to_owned(),
        });
        finalized.bindings.complete = false;
    }
    if !experience.guard_reason.is_empty() {
        finalized.bindings.missing.push(Binding {
            kind: "authoring_experience".to_owned(),
            node_id: String::new(),
            field: "experienceDecision".to_owned(),
            requested: String::new(),
            resolved_id: String::new(),
            alternatives: Vec::new(),
            reason: experience.guard_reason.clone(),
        });
        finalized.bindings.complete = false;
    }

    let readiness = match finalized.workflow.as_ref() {
        Some(wf) => proposal_workflow_readiness(wf, &finalized.parse_issues),
        None => ProposalReadiness {
            status: "fail".to_owned(),
            issues: Vec::new(),
        },
    };
    let (assumptions, risks) = proposal_signals(
        &compiled.brief,
        &finalized.bindings,
        &finalized.mode,
        &readiness,
        finalized.provider_guarded,
    );

    let mut intent_contract: BTreeMap<String, String> = BTreeMap::new();
    let mut recovery_contract = Value::Null;
    let mut qual_intent = false;
    let mut qual_recovery = false;
    let mut qual_semantic = false;
    if let Some(ref wf) = finalized.workflow {
        if let Some(ref outputs) = wf.outputs {
            intent_contract = outputs.clone();
            qual_intent = !outputs.is_empty();
        }
        if let Some(ref rec) = wf.recovery
            && let Some(ref contract) = rec.contract
        {
            recovery_contract = serde_json::to_value(contract).unwrap_or(Value::Null);
            qual_recovery = true;
            qual_semantic = contract.version == "2";
        }
    }

    let (baseline, comparable) = parse_proposal_baseline(request.current_workflow.as_ref());
    let compared = if comparable {
        finalized.workflow.as_ref()
    } else {
        None
    };
    let (changes, steps) = compare_proposal(baseline.as_ref(), compared);
    let mut diff =
        compare_workflow_documents(request.current_workflow.as_ref(), &finalized.workflow_doc);
    if compared.is_some() {
        diff.nodes_added = steps.added;
        diff.nodes_changed = steps.changed;
        diff.nodes_removed = steps.removed;
    }
    let authority_change = summarize_authority_change(&catalog, baseline.as_ref(), compared);

    let proposal = WorkflowProposal {
        workflow: finalized.workflow_doc,
        intent_contract,
        recovery_contract,
        qualification: json!({
            "intent": qual_intent,
            "recovery": qual_recovery,
            "semantic": qual_semantic,
        }),
        assumptions,
        risks,
        readiness,
        diff,
        authority_change,
        changes,
        applicable: compiled.complete
            && finalized.bindings.complete
            && finalized.workflow.is_some(),
    };

    let mut response = Map::new();
    response.insert("mode".to_owned(), json!(finalized.mode));
    response.insert("brief".to_owned(), json!(compiled.brief));
    response.insert(
        "clarifyingQuestions".to_owned(),
        json!(compiled.clarifying_questions),
    );
    response.insert("bindings".to_owned(), json!(finalized.bindings));
    response.insert("proposal".to_owned(), json!(proposal));
    if let Some(decision) = experience.decision {
        response.insert("experienceDecision".to_owned(), json!(decision));
    }
    if finalized.provider_guarded {
        response.insert("providerGuarded".to_owned(), json!(true));
    }
    if !ai_error.is_empty() {
        response.insert("aiError".to_owned(), json!(ai_error));
    }
    if let Some(backoff) = bon_backoff {
        response.insert("bonBackoff".to_owned(), backoff);
    }
    Ok(Value::Object(response))
}

/* -------------------------- HTTP Route Handlers --------------------------- */

async fn compile_workflow_brief_core(body: Body) -> OpResult {
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "authoring_brief_invalid",
            "Invalid workflow brief",
            None,
        );
    };
    let Ok(req) = decode_compile_brief_request(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "authoring_brief_invalid",
            "Invalid workflow brief",
            None,
        );
    };
    match compile_brief(&req) {
        Ok(compiled) => OpResult::ok(&compiled),
        Err(msg) => OpResult::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "ai_prompt_too_long",
            msg,
            None,
        ),
    }
}

pub async fn compile_workflow_brief_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    if let Err(res) = authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        AI_WRITE_VIEWER_GATE,
    )
    .await
    {
        return res;
    }
    write_unversioned(compile_workflow_brief_core(body).await)
}

pub async fn compile_workflow_brief_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    if let Err(res) = authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        AI_WRITE_VIEWER_GATE,
    )
    .await
    {
        return res;
    }
    write_versioned(&req_id, compile_workflow_brief_core(body).await)
}

async fn workflow_proposal_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "authoring_proposal_invalid",
            "Invalid workflow proposal request",
            None,
        );
    };
    let Ok(request) = decode_workflow_proposal_request(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "authoring_proposal_invalid",
            "Invalid workflow proposal request",
            None,
        );
    };
    let compiled = match compile_brief(&CompileBriefRequest {
        prompt: request.prompt.clone(),
        brief: request.brief_wire.brief.clone(),
        structured_effects_provided: request.brief_wire.external_effects_provided,
    }) {
        Ok(c) => c,
        Err(msg) => {
            return OpResult::error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "ai_prompt_too_long",
                msg,
                None,
            );
        }
    };
    if compiled.brief.objective.is_empty() {
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "authoring_objective_required",
            "A business objective is required",
            None,
        );
    }
    if !compiled.complete {
        return hand_off_authoring_question(pool, ctx, &request, &compiled).await;
    }
    match build_workflow_proposal(state, pool, ctx, &request, &compiled).await {
        Ok(resp) => OpResult::ok(&resp),
        Err(err) => err,
    }
}

pub async fn workflow_proposal_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        AI_WRITE_VIEWER_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(workflow_proposal_core(&state, &ctx, body).await)
}

pub async fn workflow_proposal_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        AI_WRITE_VIEWER_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, workflow_proposal_core(&state, &ctx, body).await)
}

#[derive(Deserialize)]
struct GenerateWorkflowBody {
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    model: String,
}

pub async fn generate_workflow(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        AI_WRITE_VIEWER_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<GenerateWorkflowBody>(&bytes) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    let compiled = match compile_brief(&CompileBriefRequest {
        prompt: parsed.prompt.clone(),
        brief: IntentBrief::default(),
        structured_effects_provided: false,
    }) {
        Ok(c) => c,
        Err(msg) => {
            return write_unversioned(OpResult::error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "ai_prompt_too_long",
                msg,
                None,
            ));
        }
    };
    if compiled.brief.trigger == "pagerduty" && !compiled.complete {
        let mut params = Map::new();
        params.insert(
            "clarifyingQuestions".to_owned(),
            json!(compiled.clarifying_questions),
        );
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "authoring_brief_incomplete",
            "PagerDuty workflow intent requires clarification before generation",
            Some(params),
        ));
    }

    let catalog = build_authoring_catalog(pool, &ctx.org_id).await;
    let wire = match generate_workflow_from_prompt(
        &state,
        pool,
        &ctx,
        &parsed.prompt,
        &parsed.model,
        &catalog,
        &compiled.brief,
    )
    .await
    {
        Ok(w) => w,
        Err(err) => return write_unversioned(err),
    };
    let Some(mut wire_map) = wire.as_object().cloned() else {
        return write_unversioned(OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "authoring_proposal_invalid",
            "Generated workflow has an invalid envelope",
            None,
        ));
    };
    let mode_raw = wire_map
        .remove("mode")
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let ai_error = wire_map
        .remove("aiError")
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let bon_backoff = wire_map.remove("bonBackoff");

    let finalized = finalize_authoring_proposal(
        &parsed.prompt,
        &compiled.brief,
        &catalog,
        Value::Object(wire_map),
        &mode_raw,
    );
    if finalized.provider_guarded {
        let target_id = doc_string_field(&finalized.workflow_doc, "id");
        write_audit(
            pool,
            &ctx,
            "ai.workflow.proposal_guarded",
            Some("ai"),
            (!target_id.is_empty()).then_some(target_id),
            &json!({
                "surface": "generate_workflow_compatibility",
                "catalogVersion": finalized.bindings.catalog_version,
                "reason": finalized.guard_reason,
            }),
        )
        .await;
    }

    let mut response = finalized
        .workflow_doc
        .as_object()
        .cloned()
        .unwrap_or_default();
    response.insert("mode".to_owned(), json!(finalized.mode));
    if !ai_error.is_empty() {
        response.insert("aiError".to_owned(), json!(ai_error));
    }
    if let Some(backoff) = bon_backoff {
        response.insert("bonBackoff".to_owned(), backoff);
    }
    if finalized.provider_guarded {
        response.insert("providerGuarded".to_owned(), json!(true));
        response.insert("bindings".to_owned(), json!(finalized.bindings));
    }
    write_unversioned(OpResult::ok(&Value::Object(response)))
}

/* --------------------- Authoring Experiences Routes ----------------------- */

pub async fn list_authoring_experiences_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        AI_WRITE_VIEWER_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&req_id, OpResult::internal_error());
    };
    if let Err(denied) = check_experience_permissions(&state, &ctx).await {
        return write_versioned(&req_id, denied);
    }
    let pairs = query_pairs(&uri);
    if pairs.len() != 1 || pairs[0].0 != "workflowId" {
        return write_versioned(
            &req_id,
            experience_error_result(ExperienceError::BriefInvalid),
        );
    }
    let workflow_id = &pairs[0].1;
    if !valid_experience_id(workflow_id) {
        return write_versioned(
            &req_id,
            experience_error_result(ExperienceError::BriefInvalid),
        );
    }
    let (mut tx, _) = match open_experience_consent_tx(pool, &ctx.org_id, false, true).await {
        Ok(v) => v,
        Err(e) => return write_versioned(&req_id, experience_error_result(e)),
    };
    let rows = match db_auth::list_authoring_experiences_tx(
        &mut tx,
        &ctx.org_id,
        workflow_id,
        Utc::now(),
        (MAX_EXPERIENCE_CANDIDATES + 1) as i64,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
    };
    let truncated = rows.len() > MAX_EXPERIENCE_CANDIDATES;
    let entries: Vec<ExperienceRecord> = rows
        .into_iter()
        .take(MAX_EXPERIENCE_CANDIDATES)
        .map(|row| ExperienceRecord {
            id: row.id,
            workflow_id: row.workflow_id,
            version_id: row.workflow_version_id,
            version: row.version,
            policy_version: row.policy_version,
            registered_at: row.registered_at,
            retain_until: row.retain_until,
            outcome_evidence: "unknown",
        })
        .collect();
    if tx.commit().await.is_err() {
        return write_versioned(&req_id, OpResult::internal_error());
    }
    write_versioned(
        &req_id,
        OpResult::ok(&ExperienceList { entries, truncated }),
    )
}

pub async fn register_authoring_experience_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        EXPERIENCE_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&req_id, OpResult::internal_error());
    };
    if let Err(denied) = check_experience_permissions(&state, &ctx).await {
        return write_versioned(&req_id, denied);
    }
    if !experience_process_enabled() {
        return write_versioned(&req_id, experience_error_result(ExperienceError::Disabled));
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_versioned(
            &req_id,
            experience_error_result(ExperienceError::BriefInvalid),
        );
    };
    let Ok(fields) = decode_experience_object_raw(&bytes, &["workflowId", "versionId", "brief"])
    else {
        return write_versioned(
            &req_id,
            experience_error_result(ExperienceError::BriefInvalid),
        );
    };
    let workflow_id: String = match fields.get("workflowId") {
        Some(b) => match serde_json::from_slice(b) {
            Ok(s) => s,
            Err(_) => {
                return write_versioned(
                    &req_id,
                    experience_error_result(ExperienceError::BriefInvalid),
                );
            }
        },
        None => String::new(),
    };
    let version_id: String = match fields.get("versionId") {
        Some(b) => match serde_json::from_slice(b) {
            Ok(s) => s,
            Err(_) => {
                return write_versioned(
                    &req_id,
                    experience_error_result(ExperienceError::BriefInvalid),
                );
            }
        },
        None => String::new(),
    };
    let Some(brief_bytes) = fields.get("brief") else {
        return write_versioned(
            &req_id,
            experience_error_result(ExperienceError::BriefInvalid),
        );
    };
    if decode_experience_object_raw(brief_bytes, BRIEF_KEYS).is_err() {
        return write_versioned(
            &req_id,
            experience_error_result(ExperienceError::BriefInvalid),
        );
    }
    let Ok(brief_wire) = decode_optional_intent_brief(Some(brief_bytes)) else {
        return write_versioned(
            &req_id,
            experience_error_result(ExperienceError::BriefInvalid),
        );
    };

    let fresh_id = Uuid::new_v4().to_string();
    let Some((brief_key, brief_val)) = validate_experience_registration(
        &fresh_id,
        &ctx.org_id,
        &ctx.user_id,
        &workflow_id,
        &version_id,
        &brief_wire.brief,
    ) else {
        return write_versioned(
            &req_id,
            experience_error_result(ExperienceError::BriefInvalid),
        );
    };

    let catalog = build_authoring_catalog(pool, &ctx.org_id).await;
    let (mut tx, days) = match open_experience_consent_tx(pool, &ctx.org_id, false, false).await {
        Ok(v) => v,
        Err(e) => return write_versioned(&req_id, experience_error_result(e)),
    };
    let now = Utc::now();
    let source = match db_auth::get_authoring_experience_version_tx(
        &mut tx,
        &ctx.org_id,
        &workflow_id,
        &version_id,
        now,
    )
    .await
    {
        Ok(Some(s)) => s,
        Ok(None) => {
            return write_versioned(
                &req_id,
                experience_error_result(ExperienceError::SourceUnavailable),
            );
        }
        Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
    };
    if source.version < 1
        || compatible_experience_source(
            &catalog,
            &brief_wire.brief,
            &workflow_id,
            source.dag_json.0.get().as_bytes(),
        )
        .is_none()
    {
        return write_versioned(
            &req_id,
            experience_error_result(ExperienceError::SourceIncompatible),
        );
    }
    if db_auth::delete_expired_authoring_experience_source_tx(
        &mut tx,
        &ctx.org_id,
        &workflow_id,
        &version_id,
        &brief_key,
        now,
    )
    .await
    .is_err()
    {
        return write_versioned(&req_id, OpResult::internal_error());
    }
    let retain_until = now + ChronoDuration::days(i64::from(days));
    let inserted = match db_auth::insert_authoring_experience_tx(
        &mut tx,
        NewAuthoringExperience {
            id: &fresh_id,
            org_id: &ctx.org_id,
            workflow_id: &workflow_id,
            workflow_version_id: &version_id,
            brief_key: &brief_key,
            brief_json: &brief_val,
            policy_version: AUTHORING_EXPERIENCE_POLICY_VERSION,
            registered_at: now,
            retain_until,
            created_by: &ctx.user_id,
        },
    )
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return write_versioned(
                &req_id,
                experience_error_result(ExperienceError::BriefInvalid),
            );
        }
        Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
    };
    if tx.commit().await.is_err() {
        return write_versioned(&req_id, OpResult::internal_error());
    }

    let entry = ExperienceRecord {
        id: inserted.id.clone(),
        workflow_id: inserted.workflow_id,
        version_id: inserted.workflow_version_id,
        version: source.version,
        policy_version: inserted.policy_version,
        registered_at: inserted.registered_at,
        retain_until: inserted.retain_until,
        outcome_evidence: "unknown",
    };
    if entry.id == fresh_id {
        write_audit(
            pool,
            &ctx,
            "authoring.experience.registered",
            Some("authoring_experience"),
            Some(&entry.id),
            &json!({
                "policyVersion": AUTHORING_EXPERIENCE_POLICY_VERSION,
                "outcomeEvidence": "unknown",
            }),
        )
        .await;
    }
    write_versioned(&req_id, OpResult::ok(&entry))
}

pub async fn revoke_authoring_experience_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        EXPERIENCE_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&req_id, OpResult::internal_error());
    };
    if let Err(denied) = check_experience_permissions(&state, &ctx).await {
        return write_versioned(&req_id, denied);
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_versioned(
            &req_id,
            experience_error_result(ExperienceError::BriefInvalid),
        );
    };
    let Ok(fields) = decode_experience_object_raw(&bytes, &["id"]) else {
        return write_versioned(
            &req_id,
            experience_error_result(ExperienceError::BriefInvalid),
        );
    };
    let id: String = match fields.get("id") {
        Some(b) => match serde_json::from_slice(b) {
            Ok(s) => s,
            Err(_) => {
                return write_versioned(
                    &req_id,
                    experience_error_result(ExperienceError::BriefInvalid),
                );
            }
        },
        None => String::new(),
    };
    if !valid_experience_id(&ctx.org_id) || !valid_experience_id(&id) {
        return write_versioned(
            &req_id,
            experience_error_result(ExperienceError::BriefInvalid),
        );
    }

    let count = match db_auth::revoke_authoring_experience(pool, &ctx.org_id, &id, Utc::now()).await
    {
        Ok(c) => c,
        Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
    };
    let (revoked, changed) = if count > 0 {
        (true, true)
    } else {
        match db_auth::authoring_experience_exists(pool, &ctx.org_id, &id).await {
            Ok(exists) => (exists, false),
            Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
        }
    };
    if changed {
        write_audit(
            pool,
            &ctx,
            "authoring.experience.revoked",
            Some("authoring_experience"),
            Some(&id),
            &json!({ "policyVersion": AUTHORING_EXPERIENCE_POLICY_VERSION }),
        )
        .await;
    }
    write_versioned(
        &req_id,
        OpResult::ok(&json!({ "id": id, "revoked": revoked })),
    )
}

/* --------------------- POST /[v1/]handoffs/{id}/answer -------------------- */

#[derive(Deserialize)]
struct AnswerHandoffBody {
    #[serde(default)]
    answer: String,
}

async fn answer_handoff_core(
    state: &AppState,
    ctx: &AuthContext,
    handoff_id: &str,
    body: Body,
) -> OpResult {
    if !is_person_mode(ctx.mode) || ctx.user_id.is_empty() {
        return OpResult::error(
            StatusCode::FORBIDDEN,
            "person_required",
            "Only a person can answer Janusly AI",
            None,
        );
    }
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<AnswerHandoffBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };
    let answer = parsed.answer.trim();
    let answer_runes = answer.chars().count();
    if answer.is_empty() || answer_runes > MAX_HANDOFF_ANSWER_CHARS || answer.contains('\0') {
        return handoff_answer_invalid(MAX_HANDOFF_ANSWER_CHARS);
    }

    let row = match get_handoff(pool, &ctx.org_id, handoff_id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "handoff_not_found",
                "Handoff not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };
    if row.status != "open" {
        return handoff_already_answered();
    }

    let Ok(mut draft) = serde_json::from_value::<HandoffContext>(row.context.0.clone()) else {
        return OpResult::internal_error();
    };
    draft.answers.push(answer.to_owned());
    let request = draft.to_request();
    let prompt_runes = request.prompt.chars().count();
    if prompt_runes > MAX_BRIEF_PROMPT_CHARS {
        let over = prompt_runes - MAX_BRIEF_PROMPT_CHARS;
        return handoff_answer_invalid(answer_runes.saturating_sub(over));
    }

    let compiled = match compile_brief(&CompileBriefRequest {
        prompt: request.prompt.clone(),
        brief: request.brief_wire.brief.clone(),
        structured_effects_provided: request.brief_wire.external_effects_provided,
    }) {
        Ok(c) => c,
        Err(msg) => {
            return OpResult::error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "ai_prompt_too_long",
                msg,
                None,
            );
        }
    };

    let proposal = if compiled.complete {
        match build_workflow_proposal(state, pool, ctx, &request, &compiled).await {
            Ok(p) => Some(p),
            Err(err) => return err,
        }
    } else if compiled.clarifying_questions.is_empty() {
        return brief_incomplete_result();
    } else {
        None
    };

    let Ok(mut tx) = pool.begin().await else {
        return OpResult::internal_error();
    };
    let mut metadata = Map::new();
    metadata.insert("kind".to_owned(), json!(row.kind));
    metadata.insert("requestedBy".to_owned(), json!(row.requested_by));
    let outcome = if let Some(prop) = proposal {
        metadata.insert("outcome".to_owned(), json!("proposal"));
        json!({ "kind": "proposal", "proposal": prop })
    } else {
        draft.questions = Some(compiled.clarifying_questions);
        let Ok(next) = open_handoff_tx(
            &mut tx,
            ctx,
            &row.requested_by,
            &draft,
            row.workflow_id.as_deref(),
            row.draft_name.as_deref(),
            false,
        )
        .await
        else {
            return OpResult::internal_error();
        };
        metadata.insert("outcome".to_owned(), json!("handoff"));
        metadata.insert("nextHandoffId".to_owned(), json!(next.id));
        json!({ "kind": "handoff", "handoffId": next.id })
    };

    let answered = match db_auth::answer_handoff_tx(
        &mut tx,
        &ctx.org_id,
        &row.id,
        &ctx.user_id,
        answer,
        &outcome,
    )
    .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return handoff_already_answered(),
        Err(_) => return OpResult::internal_error(),
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "handoff.answered",
            target_type: Some("handoff"),
            target_id: Some(&row.id),
            metadata: &Value::Object(metadata),
        },
    )
    .await
    .is_err()
    {
        return OpResult::internal_error();
    }
    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }

    OpResult::ok(&HandoffEnvelope {
        handoff: handoff_view(answered),
    })
}

pub async fn answer_handoff_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(handoff_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        HANDOFF_ANSWER_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(answer_handoff_core(&state, &ctx, &handoff_id, body).await)
}

pub async fn answer_handoff_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(handoff_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        HANDOFF_ANSWER_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(
        &req_id,
        answer_handoff_core(&state, &ctx, &handoff_id, body).await,
    )
}
