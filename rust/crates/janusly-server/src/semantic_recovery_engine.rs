use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use janusly_core::ai::{CallContext, GenerateTextInput};
use janusly_core::ops_rollout::{
    RecoveryAutonomyProfile, RecoveryFailureClass, combine_recovery_autonomy_profiles,
    resolve_recovery_autonomy_profile,
};
use janusly_core::orgconfig::scrub_secret_shapes;
use janusly_core::rbac::{Mode, Source};
use janusly_core::runstart::{new_uuid_v7, run_event_actor_id};
use janusly_core::semantic_recovery::{
    DIAGNOSIS_MAX_OUTPUT_BYTES, DIAGNOSIS_MAX_OUTPUT_UNITS, DIAGNOSIS_SYSTEM_PROMPT,
    DiagnosisEnrichment, RECOVERY_REASON_MAX_RUNES, RecoveryCaseEvidenceRef,
    RecoveryCaseTransitionReceipt, RecoveryDiagnosisFacts, SEMANTIC_RECOVERY_CASE_SOURCE,
    SemanticOutcomeViolation, SemanticRecoveryCandidatePayload, SemanticRecoveryCandidateTarget,
    SemanticRecoveryValidationPayload, SimilarCases, bounded_recovery_artifact,
    build_recovery_diagnosis, current_recovery_validation, diagnosis_clean_text,
    evaluate_semantic_outcome, extract_diagnosis_details, is_legal_recovery_case_transition,
    is_lower_hex_sha256, is_person_mode, is_recovery_case_artifact_kind,
    is_recovery_case_terminal_state, normalize_diagnosis_evidence, parse_diagnosis_enrichment,
    parse_semantic_recovery_candidate_payload, parse_semantic_recovery_validation_payload,
    prepare_semantic_replacement, semantic_recovery_replacement_path, stable_semantic_id,
    validate_recovery_case_transition_receipt,
};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row_tx};
use janusly_db::ops_rollout::{self as db_or, RecoveryCaseArtifactRow, RecoveryCaseDetailRow};
use janusly_db::run_lifecycle::{self as db_rl, NewRunEventRow};
use janusly_db::runs as db_runs;
use janusly_db::semantic_recovery::{self as db_sr, RecoveryApprovalGrantRow};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::AppState;
use crate::ai_runtime::{gate_budget, resolve_ai_config};
use crate::auth::AuthContext;
use crate::metrics::commit_with_events;
use crate::ratelimit::RateLimitOptions;
use crate::run_engine::{
    after_run_settled, load_approvals_require_second_person_tx, run_context_from_rows,
    run_snapshot_from_input_json, safe_persist_value, schedule_downstream_tx,
};

const EVENT_PAYLOAD_MAX_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub enum SemanticRecoveryError {
    NotFound,
    Conflict,
    ReceiptGone,
    ArtifactTooLarge,
    InputInvalid,
    HumanApprovalRequired,
    SelfApproval,
    PolicyBlocked(Box<RecoveryAutonomyProfile>),
    OutputInvalid {
        reason: String,
        violations: Vec<SemanticOutcomeViolation>,
    },
    Internal,
}

fn now_millis() -> DateTime<Utc> {
    let ms = Utc::now().timestamp_millis();
    DateTime::from_timestamp_millis(ms).unwrap_or_else(Utc::now)
}

fn recovery_actor_kind(actor: &AuthContext) -> &'static str {
    if matches!(actor.source, Source::Mcp | Source::Service) {
        "agent"
    } else {
        "user"
    }
}

fn approval_actor_id(actor: &AuthContext) -> String {
    if actor.mode == Mode::ServiceToken {
        format!("service-token:{}", actor.service_token_suffix)
    } else {
        actor.user_id.clone()
    }
}

fn run_event_actor_of(actor: &AuthContext) -> String {
    if actor.mode == Mode::ServiceToken && actor.service_token_suffix.is_empty() {
        actor.user_id.clone()
    } else {
        approval_actor_id(actor)
    }
}

/* --------------------- Diagnosis Facts & Optional AI ---------------------- */

pub async fn load_recovery_diagnosis_facts(
    pool: &PgPool,
    org_id: &str,
    case_id: &str,
    expected_revision: i64,
    language: &str,
) -> Result<(RecoveryCaseDetailRow, RecoveryDiagnosisFacts), SemanticRecoveryError> {
    if org_id.is_empty() || case_id.is_empty() || expected_revision < 1 {
        return Err(SemanticRecoveryError::InputInvalid);
    }
    let case_row = match db_or::get_recovery_case(pool, org_id, case_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return Err(SemanticRecoveryError::NotFound),
        Err(_) => return Err(SemanticRecoveryError::Internal),
    };
    if case_row.source != SEMANTIC_RECOVERY_CASE_SOURCE
        || case_row.revision != expected_revision
        || (case_row.state != "detected" && case_row.state != "contained")
    {
        return Err(SemanticRecoveryError::Conflict);
    }

    let has_workflow = case_row
        .workflow_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let mut facts = RecoveryDiagnosisFacts {
        language: language.to_owned(),
        message: case_row.message.clone(),
        details: extract_diagnosis_details(case_row.details_json.as_ref().map(|j| j.0.get())),
        run_id: case_row.run_id.clone(),
        source_node_id: case_row.source_node_id.clone(),
        detector_id: case_row.detector_id.clone(),
        detector_kind: case_row.detector_kind.clone(),
        action: case_row.action.clone(),
        has_workflow,
        workflow_snapshot_available: false,
        recovery_contract_available: false,
        autonomy_level: None,
        similar_cases: SimilarCases::default(),
    };

    if let Ok(Some(run)) = db_runs::get_run(pool, &case_row.run_id, org_id).await {
        facts.workflow_snapshot_available = true;
        if let Some(input_raw) = run.input_json.as_ref().map(|j| j.0.get())
            && let Ok((wf, _)) = run_snapshot_from_input_json(input_raw)
            && let Some(contract) = wf.recovery.as_ref().and_then(|r| r.contract.as_ref())
        {
            facts.recovery_contract_available = true;
            let profile = resolve_recovery_autonomy_profile(
                Some(contract),
                RecoveryFailureClass::Semantic {
                    detector_id: &case_row.detector_id,
                },
            );
            facts.autonomy_level = profile.level;
        }
    }

    // Comparable evidence is aggregate-only and fail-soft.
    let wf_id_opt = has_workflow
        .then_some(case_row.workflow_id.as_deref())
        .flatten();
    if let Ok(counts) = db_sr::count_similar_semantic_cases(
        pool,
        org_id,
        &case_row.detector_id,
        &case_row.id,
        wf_id_opt,
    )
    .await
    {
        facts.similar_cases = SimilarCases {
            total: counts.total,
            recovered: counts.recovered,
            recurred: counts.recurred,
            accepted_loss: counts.accepted_loss,
        };
    }

    Ok((case_row, facts))
}

pub async fn optional_recovery_diagnosis_enrichment(
    state: &AppState,
    pool: &PgPool,
    ctx: &AuthContext,
    has_ai_write: bool,
    case_id: &str,
    expected_revision: i64,
    language: &str,
) -> Option<DiagnosisEnrichment> {
    if !has_ai_write {
        return None;
    }
    let (client, settings) = resolve_ai_config(pool, &ctx.org_id).await;
    if !client.configured() {
        return None;
    }
    let (_, facts) =
        load_recovery_diagnosis_facts(pool, &ctx.org_id, case_id, expected_revision, language)
            .await
            .ok()?;

    let evidence = normalize_diagnosis_evidence(facts.ai_evidence());
    if evidence.message.is_empty() {
        return None;
    }
    let raw_evidence = serde_json::to_string(&evidence).ok()?;
    let mut system = DIAGNOSIS_SYSTEM_PROMPT.to_owned();
    if evidence.language == "es" {
        system.push_str(
            "\n- Write summary, cause, evidence and counterEvidence in Spanish. Keep JSON keys and id in English.",
        );
    }
    let base_prompt = format!(
        "BEGIN_UNTRUSTED_INCIDENT_EVIDENCE_JSON\n{raw_evidence}\nEND_UNTRUSTED_INCIDENT_EVIDENCE_JSON"
    );

    let mut prompt = base_prompt.clone();
    for attempt in 0..2 {
        if let Some(limiter) = state.limiter.as_ref()
            && limiter
                .enforce(
                    &ctx.org_id,
                    RateLimitOptions {
                        name: "ai",
                        max: settings.rate_limit_per_min,
                        window: Duration::from_secs(60),
                    },
                )
                .await
                .is_err()
        {
            return None;
        }
        let gate = gate_budget(pool, &ctx.org_id, &ctx.user_id, "ai.recovery.diagnosed").await;
        if !gate.allowed {
            return None;
        }

        let generated = client
            .generate_text(
                pool,
                GenerateTextInput {
                    system: system.clone(),
                    prompt: prompt.clone(),
                    response_format: "json".to_owned(),
                    model_hint: String::new(),
                    cache_system_prompt: true,
                    max_output_units: DIAGNOSIS_MAX_OUTPUT_UNITS as i32,
                    context: CallContext {
                        org_id: ctx.org_id.clone(),
                        user_id: ctx.user_id.clone(),
                        workflow_id: String::new(),
                        run_id: String::new(),
                        node_id: String::new(),
                    },
                },
            )
            .await
            .ok()?;
        if generated.truncated || generated.text.len() > DIAGNOSIS_MAX_OUTPUT_BYTES {
            return None;
        }
        match parse_diagnosis_enrichment(&generated.text) {
            Ok(enrichment) => return Some(enrichment),
            Err(parse_err) if attempt == 0 => {
                prompt = format!(
                    "{base_prompt}\n\nYour previous response violated the required JSON envelope ({}). Return ONLY a corrected object with the exact schema.",
                    diagnosis_clean_text(&parse_err, 240)
                );
            }
            Err(_) => return None,
        }
    }
    None
}

/* --------------------- Governed Case Advancement -------------------------- */

struct RecoveryArtifactInput {
    kind: &'static str,
    payload: Value,
}

struct RecoveryTransitionStep {
    from: &'static str,
    to: &'static str,
    reason: String,
}

struct AdvanceResult {
    case_row: RecoveryCaseDetailRow,
    artifacts: Vec<RecoveryCaseArtifactRow>,
}

async fn advance_recovery_case(
    pool: &PgPool,
    ctx: &AuthContext,
    case_id: &str,
    expected_revision: i64,
    artifacts: Vec<RecoveryArtifactInput>,
    steps: Vec<RecoveryTransitionStep>,
    audit_action: &'static str,
) -> Result<AdvanceResult, SemanticRecoveryError> {
    if ctx.org_id.is_empty()
        || ctx.user_id.is_empty()
        || case_id.is_empty()
        || expected_revision < 1
        || steps.is_empty()
    {
        return Err(SemanticRecoveryError::InputInvalid);
    }
    for step in &steps {
        if !is_legal_recovery_case_transition(step.from, step.to) || step.reason.trim().is_empty() {
            return Err(SemanticRecoveryError::InputInvalid);
        }
    }

    struct PreparedArtifact {
        id: String,
        kind: &'static str,
        hash: String,
        raw: String,
    }
    let mut prepared = Vec::with_capacity(artifacts.len());
    for art in artifacts {
        if !is_recovery_case_artifact_kind(art.kind) {
            return Err(SemanticRecoveryError::InputInvalid);
        }
        let (raw, hash) = bounded_recovery_artifact(&art.payload)
            .map_err(|_| SemanticRecoveryError::ArtifactTooLarge)?;
        prepared.push(PreparedArtifact {
            id: stable_semantic_id("rca", &[case_id, art.kind, &hash]),
            kind: art.kind,
            hash,
            raw,
        });
    }

    let now = now_millis();
    let actor_kind = recovery_actor_kind(ctx);
    let mut tx = pool
        .begin()
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;

    let mut current =
        match db_sr::get_recovery_case_for_update_tx(&mut tx, &ctx.org_id, case_id).await {
            Ok(Some(row)) => row,
            Ok(None) => return Err(SemanticRecoveryError::NotFound),
            Err(_) => return Err(SemanticRecoveryError::Internal),
        };
    if current.revision != expected_revision || current.state != steps[0].from {
        return Err(SemanticRecoveryError::Conflict);
    }

    db_sr::revoke_recovery_approval_grants_tx(&mut tx, &ctx.org_id, case_id, now)
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;

    let mut inserted_artifacts = Vec::with_capacity(prepared.len());
    for art in &prepared {
        let row = db_sr::insert_recovery_case_artifact_tx(
            &mut tx,
            &art.id,
            &ctx.org_id,
            case_id,
            art.kind,
            &art.raw,
            &art.hash,
            actor_kind,
            Some(&ctx.user_id),
            now,
        )
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;
        inserted_artifacts.push(row);
    }

    let mut revision = current.revision;
    for (index, step) in steps.iter().enumerate() {
        if index > 0 && steps[index - 1].to != step.from {
            return Err(SemanticRecoveryError::InputInvalid);
        }
        let occurred_at = now + ChronoDuration::milliseconds(index as i64);
        let mut evidence = vec![RecoveryCaseEvidenceRef {
            kind: "run".to_owned(),
            id: current.run_id.clone(),
            sha256: String::new(),
        }];
        for art in &inserted_artifacts {
            evidence.push(RecoveryCaseEvidenceRef {
                kind: "case_artifact".to_owned(),
                id: art.id.clone(),
                sha256: art.payload_sha256.clone(),
            });
        }
        let receipt = RecoveryCaseTransitionReceipt {
            case_id: case_id.to_owned(),
            from: step.from.to_owned(),
            to: step.to.to_owned(),
            actor_kind: actor_kind.to_owned(),
            actor_id: ctx.user_id.clone(),
            evidence: evidence.clone(),
            reason: step.reason.trim().to_owned(),
        };
        if !validate_recovery_case_transition_receipt(&receipt).is_empty() {
            return Err(SemanticRecoveryError::Internal);
        }
        let moved = match db_sr::advance_recovery_case_state_at_revision_tx(
            &mut tx,
            &ctx.org_id,
            case_id,
            step.from,
            step.to,
            revision,
            occurred_at,
            is_recovery_case_terminal_state(step.to),
        )
        .await
        {
            Ok(Some(row)) => row,
            Ok(None) => return Err(SemanticRecoveryError::Conflict),
            Err(_) => return Err(SemanticRecoveryError::Internal),
        };

        let evidence_json = serde_json::to_string(&evidence).unwrap_or_else(|_| "[]".to_owned());
        let rev_str = revision.to_string();
        let trans_id = stable_semantic_id("sct", &[case_id, step.from, step.to, &rev_str]);
        let inserted = db_sr::insert_recovery_case_transition_tx(
            &mut tx,
            &trans_id,
            &ctx.org_id,
            case_id,
            step.from,
            step.to,
            actor_kind,
            Some(&ctx.user_id),
            &evidence_json,
            Some(&receipt.reason),
            occurred_at,
        )
        .await
        .map_err(|_| SemanticRecoveryError::ReceiptGone)?;
        if inserted != 1 {
            return Err(SemanticRecoveryError::ReceiptGone);
        }
        current = moved;
        revision = current.revision;
    }

    let artifact_ids: Vec<&str> = inserted_artifacts.iter().map(|a| a.id.as_str()).collect();
    let audit_id = Uuid::new_v4().to_string();
    let meta = json!({
        "from": steps[0].from,
        "to": steps[steps.len() - 1].to,
        "revision": revision,
        "artifactIds": artifact_ids,
    });
    insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: Some(&ctx.user_id),
            action: audit_action,
            target_type: Some("recovery_case"),
            target_id: Some(case_id),
            metadata: &meta,
        },
    )
    .await
    .map_err(|_| SemanticRecoveryError::Internal)?;

    tx.commit()
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;
    Ok(AdvanceResult {
        case_row: current,
        artifacts: inserted_artifacts,
    })
}

/* --------------------- 1. Diagnose ---------------------------------------- */

pub struct DiagnoseResult {
    pub case_row: RecoveryCaseDetailRow,
    pub diagnosis: RecoveryCaseArtifactRow,
    pub mode: String,
}

pub async fn diagnose_recovery_case(
    pool: &PgPool,
    ctx: &AuthContext,
    case_id: &str,
    expected_revision: i64,
    language: &str,
    enrichment: Option<DiagnosisEnrichment>,
) -> Result<DiagnoseResult, SemanticRecoveryError> {
    if ctx.org_id.is_empty()
        || ctx.user_id.is_empty()
        || case_id.is_empty()
        || expected_revision < 1
    {
        return Err(SemanticRecoveryError::InputInvalid);
    }
    let (case_row, facts) =
        load_recovery_diagnosis_facts(pool, &ctx.org_id, case_id, expected_revision, language)
            .await?;
    let diagnosis = build_recovery_diagnosis(&facts, enrichment);
    let reason = if diagnosis.mode == "ai_enriched" {
        "AI-enriched diagnosis recorded from bounded evidence"
    } else {
        "Deterministic evidence diagnosis recorded"
    };
    let mut steps = Vec::new();
    if case_row.state == "detected" && case_row.action == "observe" {
        steps.push(RecoveryTransitionStep {
            from: "detected",
            to: "diagnosed",
            reason: reason.to_owned(),
        });
    } else {
        if case_row.state == "detected" {
            steps.push(RecoveryTransitionStep {
                from: "detected",
                to: "contained",
                reason: "Contained before diagnosis to prevent unverified downstream effects"
                    .to_owned(),
            });
        }
        steps.push(RecoveryTransitionStep {
            from: "contained",
            to: "diagnosed",
            reason: reason.to_owned(),
        });
    }

    let mode = diagnosis.mode.clone();
    let diag_val = serde_json::to_value(&diagnosis).map_err(|_| SemanticRecoveryError::Internal)?;
    let advanced = advance_recovery_case(
        pool,
        ctx,
        case_id,
        expected_revision,
        vec![RecoveryArtifactInput {
            kind: "diagnosis",
            payload: diag_val,
        }],
        steps,
        "recovery.case.diagnosed",
    )
    .await?;
    let diag_artifact = advanced
        .artifacts
        .into_iter()
        .next()
        .ok_or(SemanticRecoveryError::Internal)?;
    Ok(DiagnoseResult {
        case_row: advanced.case_row,
        diagnosis: diag_artifact,
        mode,
    })
}

/* --------------------- 2. Create Candidates ------------------------------- */

pub struct ManualReplacementInput {
    pub output: Value,
    pub reason: String,
}

pub struct CreateCandidatesResult {
    pub case_row: RecoveryCaseDetailRow,
    pub candidates: Vec<RecoveryCaseArtifactRow>,
}

fn build_recovery_candidate_artifacts(
    case_row: &RecoveryCaseDetailRow,
    manual_replacement: Option<&ManualReplacementInput>,
    accept_loss_reason: &str,
) -> Result<Vec<RecoveryArtifactInput>, SemanticRecoveryError> {
    let evidence = vec![
        RecoveryCaseEvidenceRef {
            kind: "run".to_owned(),
            id: case_row.run_id.clone(),
            sha256: String::new(),
        },
        RecoveryCaseEvidenceRef {
            kind: "run_node".to_owned(),
            id: format!("{}:{}", case_row.run_id, case_row.source_node_id),
            sha256: String::new(),
        },
        RecoveryCaseEvidenceRef {
            kind: "semantic_detector".to_owned(),
            id: case_row.detector_id.clone(),
            sha256: String::new(),
        },
    ];
    let mut artifacts = Vec::with_capacity(3);
    if let Some(manual) = manual_replacement {
        if case_row.action != "quarantine" {
            return Err(SemanticRecoveryError::InputInvalid);
        }
        let reason = manual.reason.trim();
        if reason.is_empty() || reason.chars().count() > RECOVERY_REASON_MAX_RUNES {
            return Err(SemanticRecoveryError::InputInvalid);
        }
        let payload = SemanticRecoveryCandidatePayload {
            kind: "replace_output".to_owned(),
            decision: "replace".to_owned(),
            output: Some(manual.output.clone()),
            target: None,
            reason: reason.to_owned(),
            risk: "medium".to_owned(),
            evidence: evidence.clone(),
            expected_result: "The source output satisfies every deterministic semantic detector before downstream work resumes".to_owned(),
            required_permissions: vec!["recovery.write".to_owned()],
        };
        artifacts.push(RecoveryArtifactInput {
            kind: "candidate",
            payload: serde_json::to_value(payload).map_err(|_| SemanticRecoveryError::Internal)?,
        });
    }

    if let Some(wf_id) = case_row
        .workflow_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let repair_payload = SemanticRecoveryCandidatePayload {
            kind: "repair_workflow".to_owned(),
            decision: "manual_follow_up".to_owned(),
            output: None,
            target: Some(SemanticRecoveryCandidateTarget {
                workflow_id: wf_id.to_owned(),
                workflow_version_id: case_row.workflow_version_id.clone(),
                detector_id: String::new(),
            }),
            reason: "Create and qualify a successor from the exact incident workflow version before changing future executions".to_owned(),
            risk: "medium".to_owned(),
            evidence: evidence.clone(),
            expected_result: "A separately saved and qualified successor workflow addresses the failure without mutating this immutable run snapshot".to_owned(),
            required_permissions: vec!["recovery.write".to_owned(), "workflows.write".to_owned()],
        };
        artifacts.push(RecoveryArtifactInput {
            kind: "candidate",
            payload: serde_json::to_value(repair_payload)
                .map_err(|_| SemanticRecoveryError::Internal)?,
        });

        if manual_replacement.is_none() {
            let adjust_payload = SemanticRecoveryCandidatePayload {
                kind: "adjust_detector".to_owned(),
                decision: "manual_follow_up".to_owned(),
                output: None,
                target: Some(SemanticRecoveryCandidateTarget {
                    workflow_id: wf_id.to_owned(),
                    workflow_version_id: case_row.workflow_version_id.clone(),
                    detector_id: case_row.detector_id.clone(),
                }),
                reason: "Review the exact detector against labeled pass and violation fixtures in a successor workflow version".to_owned(),
                risk: "high".to_owned(),
                evidence: evidence.clone(),
                expected_result: "A qualified detector revision reduces false classification without rewriting incident evidence".to_owned(),
                required_permissions: vec!["recovery.write".to_owned(), "workflows.write".to_owned()],
            };
            artifacts.push(RecoveryArtifactInput {
                kind: "candidate",
                payload: serde_json::to_value(adjust_payload)
                    .map_err(|_| SemanticRecoveryError::Internal)?,
            });
        }
    }

    let trimmed_accept = accept_loss_reason.trim();
    if trimmed_accept.chars().count() > RECOVERY_REASON_MAX_RUNES {
        return Err(SemanticRecoveryError::InputInvalid);
    }
    let accept_reason = if trimmed_accept.is_empty() {
        "Explicitly accept the business outcome loss after human review"
    } else {
        trimmed_accept
    };
    let accept_payload = SemanticRecoveryCandidatePayload {
        kind: "accept_loss".to_owned(),
        decision: "accept_loss".to_owned(),
        output: None,
        target: None,
        reason: accept_reason.to_owned(),
        risk: "high".to_owned(),
        evidence,
        expected_result:
            "The case closes as an explicitly accepted loss without changing the source output"
                .to_owned(),
        required_permissions: vec!["recovery.write".to_owned()],
    };
    artifacts.push(RecoveryArtifactInput {
        kind: "candidate",
        payload: serde_json::to_value(accept_payload)
            .map_err(|_| SemanticRecoveryError::Internal)?,
    });

    if artifacts.is_empty() || artifacts.len() > 3 {
        return Err(SemanticRecoveryError::InputInvalid);
    }
    Ok(artifacts)
}

pub async fn create_recovery_candidates(
    pool: &PgPool,
    ctx: &AuthContext,
    case_id: &str,
    expected_revision: i64,
    manual_replacement: Option<&ManualReplacementInput>,
    accept_loss_reason: &str,
) -> Result<CreateCandidatesResult, SemanticRecoveryError> {
    if ctx.org_id.is_empty()
        || ctx.user_id.is_empty()
        || case_id.is_empty()
        || expected_revision < 1
    {
        return Err(SemanticRecoveryError::InputInvalid);
    }
    let case_row = match db_or::get_recovery_case(pool, &ctx.org_id, case_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return Err(SemanticRecoveryError::NotFound),
        Err(_) => return Err(SemanticRecoveryError::Internal),
    };
    if case_row.source != SEMANTIC_RECOVERY_CASE_SOURCE
        || case_row.revision != expected_revision
        || case_row.state != "diagnosed"
    {
        return Err(SemanticRecoveryError::Conflict);
    }
    let artifacts =
        build_recovery_candidate_artifacts(&case_row, manual_replacement, accept_loss_reason)?;
    let advanced = advance_recovery_case(
        pool,
        ctx,
        case_id,
        expected_revision,
        artifacts,
        vec![RecoveryTransitionStep {
            from: "diagnosed",
            to: "candidates_ready",
            reason: "Bounded recovery candidates recorded".to_owned(),
        }],
        "recovery.case.candidates_created",
    )
    .await?;
    Ok(CreateCandidatesResult {
        case_row: advanced.case_row,
        candidates: advanced.artifacts,
    })
}

/* --------------------- 3. Validate Candidate ------------------------------ */

pub struct ValidateCandidateResult {
    pub case_row: RecoveryCaseDetailRow,
    pub validation: RecoveryCaseArtifactRow,
    pub passed: bool,
}

async fn evaluate_semantic_recovery_candidate(
    pool: &PgPool,
    org_id: &str,
    case_id: &str,
    candidate_artifact_id: &str,
) -> Result<SemanticRecoveryValidationPayload, SemanticRecoveryError> {
    let case_row = match db_or::get_recovery_case(pool, org_id, case_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return Err(SemanticRecoveryError::NotFound),
        Err(_) => return Err(SemanticRecoveryError::Internal),
    };
    if case_row.source != SEMANTIC_RECOVERY_CASE_SOURCE {
        return Err(SemanticRecoveryError::Conflict);
    }
    let artifact =
        match db_sr::get_recovery_case_artifact(pool, org_id, case_id, candidate_artifact_id).await
        {
            Ok(Some(row)) if row.kind == "candidate" => row,
            Ok(_) => return Err(SemanticRecoveryError::Conflict),
            Err(_) => return Err(SemanticRecoveryError::Internal),
        };
    let mut result = SemanticRecoveryValidationPayload {
        candidate_artifact_id: artifact.id.clone(),
        candidate_sha256: artifact.payload_sha256.clone(),
        case_revision: case_row.revision,
        passed: false,
        summary: String::new(),
    };
    let payload_str = artifact
        .payload_json
        .as_ref()
        .map(|j| j.0.get())
        .unwrap_or("");
    let candidate = parse_semantic_recovery_candidate_payload(payload_str)
        .map_err(|_| SemanticRecoveryError::InputInvalid)?;

    match candidate.decision.as_str() {
        "accept_loss" => {
            result.passed = true;
            result.summary =
                "Loss acknowledgement is structurally valid and still requires human approval"
                    .to_owned();
            return Ok(result);
        }
        "manual_follow_up" => {
            let Some(ref target) = candidate.target else {
                return Err(SemanticRecoveryError::InputInvalid);
            };
            let Some(ref wf_id) = case_row.workflow_id else {
                return Err(SemanticRecoveryError::InputInvalid);
            };
            if &target.workflow_id != wf_id
                || target.workflow_version_id != case_row.workflow_version_id
                || (candidate.kind == "adjust_detector"
                    && target.detector_id != case_row.detector_id)
            {
                return Err(SemanticRecoveryError::InputInvalid);
            }
            result.summary = match candidate.kind.as_str() {
                "repair_workflow" => "Workflow repair requires an independently saved and qualified successor version before recovery can be applied".to_owned(),
                "adjust_detector" => "Detector adjustment requires an independently saved and qualified successor version and cannot rewrite this immutable run snapshot".to_owned(),
                _ => return Err(SemanticRecoveryError::InputInvalid),
            };
            return Ok(result);
        }
        "replace" => {}
        _ => return Err(SemanticRecoveryError::InputInvalid),
    }

    let run = match db_runs::get_run(pool, &case_row.run_id, org_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return Err(SemanticRecoveryError::Conflict),
        Err(_) => return Err(SemanticRecoveryError::Conflict),
    };
    let input_raw = run.input_json.as_ref().map(|j| j.0.get()).unwrap_or("");
    let (wf, _) =
        run_snapshot_from_input_json(input_raw).map_err(|_| SemanticRecoveryError::Conflict)?;
    let contract = wf
        .recovery
        .as_ref()
        .and_then(|r| r.contract.as_ref())
        .filter(|c| c.version == "2")
        .ok_or(SemanticRecoveryError::Conflict)?;

    let profile = resolve_recovery_autonomy_profile(
        Some(contract),
        RecoveryFailureClass::Semantic {
            detector_id: &case_row.detector_id,
        },
    );
    if !profile.capabilities.apply_with_approval {
        result.summary = "Recovery contract does not permit replacement output".to_owned();
        return Ok(result);
    }

    let (persisted_output, _) = match prepare_semantic_replacement(candidate.output.as_ref()) {
        Ok(pair) => pair,
        Err(invalid_reason) => {
            result.summary = invalid_reason.to_owned();
            return Ok(result);
        }
    };

    let nodes = db_sr::list_run_nodes_for_validation(pool, &case_row.run_id)
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;
    let evaluation = evaluate_semantic_outcome(
        Some(contract),
        &case_row.source_node_id,
        &persisted_output,
        &run_context_from_rows(&nodes),
    );
    if evaluation.evaluated == 0 {
        result.summary = "No deterministic detector evaluated the replacement output".to_owned();
        return Ok(result);
    }
    if !evaluation.violations.is_empty() {
        result.summary =
            "Replacement output still violates the business outcome contract".to_owned();
        return Ok(result);
    }
    result.passed = true;
    result.summary = "Replacement output passed every deterministic detector".to_owned();
    Ok(result)
}

pub async fn validate_recovery_case_candidate(
    pool: &PgPool,
    ctx: &AuthContext,
    case_id: &str,
    expected_revision: i64,
    candidate_artifact_id: &str,
) -> Result<ValidateCandidateResult, SemanticRecoveryError> {
    if ctx.org_id.is_empty()
        || ctx.user_id.is_empty()
        || case_id.is_empty()
        || expected_revision < 1
        || candidate_artifact_id.is_empty()
    {
        return Err(SemanticRecoveryError::InputInvalid);
    }
    let validation =
        evaluate_semantic_recovery_candidate(pool, &ctx.org_id, case_id, candidate_artifact_id)
            .await?;
    if validation.case_revision != expected_revision {
        return Err(SemanticRecoveryError::Conflict);
    }
    let next_state = if validation.passed {
        "awaiting_approval"
    } else {
        "candidates_ready"
    };
    let steps = vec![
        RecoveryTransitionStep {
            from: "candidates_ready",
            to: "validating",
            reason: "Candidate validation started".to_owned(),
        },
        RecoveryTransitionStep {
            from: "validating",
            to: next_state,
            reason: validation.summary.clone(),
        },
    ];
    let passed = validation.passed;
    let val_json =
        serde_json::to_value(&validation).map_err(|_| SemanticRecoveryError::Internal)?;
    let advanced = advance_recovery_case(
        pool,
        ctx,
        case_id,
        expected_revision,
        vec![RecoveryArtifactInput {
            kind: "validation",
            payload: val_json,
        }],
        steps,
        "recovery.case.validated",
    )
    .await?;
    let validation_artifact = advanced
        .artifacts
        .into_iter()
        .next()
        .ok_or(SemanticRecoveryError::Internal)?;
    Ok(ValidateCandidateResult {
        case_row: advanced.case_row,
        validation: validation_artifact,
        passed,
    })
}

/* --------------------- 4. Approve Candidate ------------------------------- */

pub async fn approve_recovery_candidate(
    pool: &PgPool,
    ctx: &AuthContext,
    case_id: &str,
    expected_revision: i64,
    candidate_artifact_id: &str,
    validation_artifact_id: &str,
) -> Result<RecoveryApprovalGrantRow, SemanticRecoveryError> {
    if ctx.org_id.is_empty()
        || ctx.user_id.is_empty()
        || case_id.is_empty()
        || expected_revision < 1
        || candidate_artifact_id.is_empty()
        || validation_artifact_id.is_empty()
    {
        return Err(SemanticRecoveryError::InputInvalid);
    }
    if !is_person_mode(ctx.mode) {
        return Err(SemanticRecoveryError::HumanApprovalRequired);
    }

    let now = now_millis();
    let mut tx = pool
        .begin()
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;

    let case_row = match db_sr::get_recovery_case_for_update_tx(&mut tx, &ctx.org_id, case_id).await
    {
        Ok(Some(row)) => row,
        Ok(None) => return Err(SemanticRecoveryError::NotFound),
        Err(_) => return Err(SemanticRecoveryError::Internal),
    };
    if case_row.state != "awaiting_approval"
        || case_row.revision != expected_revision
        || case_row.source != SEMANTIC_RECOVERY_CASE_SOURCE
    {
        return Err(SemanticRecoveryError::Conflict);
    }

    let candidate = match db_sr::get_recovery_case_artifact_tx(
        &mut tx,
        &ctx.org_id,
        case_id,
        candidate_artifact_id,
    )
    .await
    {
        Ok(Some(row)) if row.kind == "candidate" => row,
        Ok(_) => return Err(SemanticRecoveryError::Conflict),
        Err(_) => return Err(SemanticRecoveryError::Internal),
    };
    let validation = match db_sr::get_recovery_case_artifact_tx(
        &mut tx,
        &ctx.org_id,
        case_id,
        validation_artifact_id,
    )
    .await
    {
        Ok(Some(row)) if row.kind == "validation" => row,
        Ok(_) => return Err(SemanticRecoveryError::Conflict),
        Err(_) => return Err(SemanticRecoveryError::Internal),
    };
    let val_str = validation
        .payload_json
        .as_ref()
        .map(|j| j.0.get())
        .unwrap_or("");
    let val_payload = parse_semantic_recovery_validation_payload(val_str)
        .map_err(|_| SemanticRecoveryError::Conflict)?;
    if !val_payload.passed
        || val_payload.candidate_artifact_id != candidate.id
        || val_payload.candidate_sha256 != candidate.payload_sha256
        || !current_recovery_validation(val_payload.case_revision, case_row.revision)
    {
        return Err(SemanticRecoveryError::Conflict);
    }

    let mut client_ids = Vec::new();
    for actor_opt in [&candidate.actor_id, &validation.actor_id] {
        if let Some(id) = actor_opt.as_deref().and_then(|s| s.strip_prefix("agent:")) {
            client_ids.push(id.to_owned());
        }
    }
    let creators = db_sr::list_agent_client_creators_tx(&mut tx, &ctx.org_id, &client_ids)
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;
    let require_second_person = load_approvals_require_second_person_tx(&mut tx, &ctx.org_id)
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;
    let self_approved = creators.iter().any(|c| c.created_by == ctx.user_id);
    if require_second_person && self_approved {
        return Err(SemanticRecoveryError::SelfApproval);
    }

    db_sr::revoke_recovery_approval_grants_tx(&mut tx, &ctx.org_id, case_id, now)
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;

    // Exact 30-minute delta satisfies recovery_approval_grants_expiry_check.
    let expires_at = now + ChronoDuration::minutes(30);
    let grant_id = Uuid::new_v4().to_string();
    let grant = db_sr::insert_recovery_approval_grant_tx(
        &mut tx,
        &grant_id,
        &ctx.org_id,
        case_id,
        &candidate.id,
        &validation.id,
        case_row.revision,
        &ctx.user_id,
        expires_at,
        now,
    )
    .await
    .map_err(|_| SemanticRecoveryError::Internal)?;

    let audit_id = Uuid::new_v4().to_string();
    let meta = json!({
        "candidateArtifactId": candidate.id,
        "validationArtifactId": validation.id,
        "caseRevision": case_row.revision,
        "expiresAt": expires_at.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        "selfApproved": self_approved,
    });
    insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: Some(&ctx.user_id),
            action: "recovery.case.approved",
            target_type: Some("recovery_case"),
            target_id: Some(case_id),
            metadata: &meta,
        },
    )
    .await
    .map_err(|_| SemanticRecoveryError::Internal)?;

    tx.commit()
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;
    Ok(grant)
}

/* --------------------- 5. Apply / Resolve Semantic Case ------------------- */

pub struct ResolveSemanticOutcomeResult {
    pub run_id: String,
    pub source_node_id: String,
    pub decision: String,
    pub resumed: bool,
    pub resolved_case_ids: Vec<String>,
}

struct ResolutionArtifactPair {
    publication: RecoveryCaseArtifactRow,
    verification: Option<RecoveryCaseArtifactRow>,
}

pub async fn resolve_semantic_outcome_case(
    pool: &PgPool,
    ctx: &AuthContext,
    case_id: &str,
    expected_revision: i64,
    candidate_artifact_id: &str,
    validation_artifact_id: &str,
) -> Result<ResolveSemanticOutcomeResult, SemanticRecoveryError> {
    if ctx.org_id.is_empty() || ctx.user_id.is_empty() {
        return Err(SemanticRecoveryError::InputInvalid);
    }
    if case_id.is_empty()
        || case_id.chars().count() > 256
        || expected_revision < 1
        || candidate_artifact_id.is_empty()
        || validation_artifact_id.is_empty()
    {
        return Err(SemanticRecoveryError::InputInvalid);
    }

    let snapshot = match db_or::get_recovery_case(pool, &ctx.org_id, case_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return Err(SemanticRecoveryError::NotFound),
        Err(_) => return Err(SemanticRecoveryError::Internal),
    };

    let mut tx = pool
        .begin()
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;

    // Exact lock hierarchy matching Go: completion lock -> run -> run_nodes -> open cases.
    db_rl::acquire_run_completion_lock_tx(&mut tx, &snapshot.run_id)
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;
    let locked_run =
        match db_sr::lock_run_for_semantic_resolution_tx(&mut tx, &snapshot.run_id, &ctx.org_id)
            .await
        {
            Ok(Some(row)) => row,
            Ok(None) => return Err(SemanticRecoveryError::Conflict),
            Err(_) => return Err(SemanticRecoveryError::Internal),
        };
    let locked_nodes =
        db_sr::lock_run_nodes_for_semantic_resolution_tx(&mut tx, &snapshot.run_id, &ctx.org_id)
            .await
            .map_err(|_| SemanticRecoveryError::Internal)?;
    let open_cases = db_sr::lock_open_semantic_recovery_cases_tx(
        &mut tx,
        &ctx.org_id,
        &snapshot.run_id,
        &snapshot.source_node_id,
    )
    .await
    .map_err(|_| SemanticRecoveryError::Internal)?;

    let target = open_cases
        .iter()
        .find(|item| item.id == case_id)
        .cloned()
        .ok_or(SemanticRecoveryError::Conflict)?;
    if target.revision != expected_revision {
        return Err(SemanticRecoveryError::Conflict);
    }

    let candidate_artifact = match db_sr::get_recovery_case_artifact_tx(
        &mut tx,
        &ctx.org_id,
        case_id,
        candidate_artifact_id,
    )
    .await
    {
        Ok(Some(row)) if row.kind == "candidate" => row,
        Ok(_) => return Err(SemanticRecoveryError::Conflict),
        Err(_) => return Err(SemanticRecoveryError::Internal),
    };
    let validation_artifact = match db_sr::get_recovery_case_artifact_tx(
        &mut tx,
        &ctx.org_id,
        case_id,
        validation_artifact_id,
    )
    .await
    {
        Ok(Some(row)) if row.kind == "validation" => row,
        Ok(_) => return Err(SemanticRecoveryError::Conflict),
        Err(_) => return Err(SemanticRecoveryError::Internal),
    };

    let cand_str = candidate_artifact
        .payload_json
        .as_ref()
        .map(|j| j.0.get())
        .unwrap_or("");
    let val_str = validation_artifact
        .payload_json
        .as_ref()
        .map(|j| j.0.get())
        .unwrap_or("");
    let mut candidate = parse_semantic_recovery_candidate_payload(cand_str)
        .map_err(|_| SemanticRecoveryError::Conflict)?;
    let validation = parse_semantic_recovery_validation_payload(val_str)
        .map_err(|_| SemanticRecoveryError::Conflict)?;
    if !validation.passed
        || validation.candidate_artifact_id != candidate_artifact.id
        || validation.candidate_sha256 != candidate_artifact.payload_sha256
        || !current_recovery_validation(validation.case_revision, target.revision)
    {
        return Err(SemanticRecoveryError::Conflict);
    }

    candidate.reason = candidate.reason.trim().to_owned();
    if candidate.decision != "replace" && candidate.decision != "accept_loss" {
        return Err(SemanticRecoveryError::InputInvalid);
    }
    if candidate.reason.is_empty() || candidate.reason.chars().count() > RECOVERY_REASON_MAX_RUNES {
        return Err(SemanticRecoveryError::InputInvalid);
    }

    let now = now_millis();
    let grant = match db_sr::find_active_recovery_approval_grant_tx(
        &mut tx,
        &ctx.org_id,
        case_id,
        candidate_artifact_id,
        validation_artifact_id,
        expected_revision,
        now,
    )
    .await
    {
        Ok(Some(g)) => g,
        Ok(None) => return Err(SemanticRecoveryError::Conflict),
        Err(_) => return Err(SemanticRecoveryError::Conflict),
    };
    let consumed = db_sr::consume_recovery_approval_grant_tx(
        &mut tx,
        &grant.id,
        &ctx.org_id,
        case_id,
        expected_revision,
        now,
        &ctx.user_id,
    )
    .await
    .map_err(|_| SemanticRecoveryError::Conflict)?;
    if consumed != 1 {
        return Err(SemanticRecoveryError::Conflict);
    }

    let resolves_quarantine = target.source == SEMANTIC_RECOVERY_CASE_SOURCE
        && target.action == "quarantine"
        && target.state == "awaiting_approval"
        && locked_run.status == "waiting";
    let acknowledges_observation = target.source == SEMANTIC_RECOVERY_CASE_SOURCE
        && target.action == "observe"
        && target.state == "awaiting_approval"
        && candidate.decision == "accept_loss";
    if !resolves_quarantine && !acknowledges_observation {
        return Err(SemanticRecoveryError::Conflict);
    }
    if locked_run
        .replay_mode
        .as_deref()
        .is_some_and(|s| !s.is_empty())
    {
        return Err(SemanticRecoveryError::Conflict);
    }

    let input_raw = locked_run
        .input_json
        .as_ref()
        .map(|j| j.0.get())
        .unwrap_or("");
    let (wf, _) =
        run_snapshot_from_input_json(input_raw).map_err(|_| SemanticRecoveryError::Conflict)?;
    let contract = wf
        .recovery
        .as_ref()
        .and_then(|r| r.contract.as_ref())
        .filter(|c| c.version == "2")
        .ok_or(SemanticRecoveryError::Conflict)?;

    let actor_kind = recovery_actor_kind(ctx);
    let decision = candidate.decision.clone();
    let replacement_state: Option<String> = if decision == "replace" {
        let profiles: Vec<_> = open_cases
            .iter()
            .map(|item| {
                resolve_recovery_autonomy_profile(
                    Some(contract),
                    RecoveryFailureClass::Semantic {
                        detector_id: &item.detector_id,
                    },
                )
            })
            .collect();
        let autonomy = combine_recovery_autonomy_profiles(&profiles);
        if !autonomy.capabilities.apply_with_approval {
            return Err(SemanticRecoveryError::PolicyBlocked(Box::new(autonomy)));
        }
        let (persisted_output, state_str) = prepare_semantic_replacement(candidate.output.as_ref())
            .map_err(|reason| SemanticRecoveryError::OutputInvalid {
                reason: reason.to_owned(),
                violations: Vec::new(),
            })?;
        let eval = evaluate_semantic_outcome(
            Some(contract),
            &target.source_node_id,
            &persisted_output,
            &run_context_from_rows(&locked_nodes),
        );
        if eval.evaluated == 0 || !eval.violations.is_empty() {
            let reason = if !eval.violations.is_empty() {
                "Replacement output failed deterministic validation"
            } else {
                "No deterministic detector evaluated the replacement output"
            };
            return Err(SemanticRecoveryError::OutputInvalid {
                reason: reason.to_owned(),
                violations: eval.violations,
            });
        }
        Some(state_str)
    } else {
        None
    };

    let cases_to_resolve: Vec<RecoveryCaseDetailRow> = if decision == "replace" {
        open_cases
    } else {
        vec![target]
    };
    let case_ids: Vec<String> = cases_to_resolve.iter().map(|c| c.id.clone()).collect();
    let final_state = if decision == "replace" {
        "monitoring"
    } else {
        "accepted_loss"
    };

    if let Some(ref state_str) = replacement_state {
        let changed = db_sr::replace_semantic_run_node_output_tx(
            &mut tx,
            state_str,
            &snapshot.run_id,
            &snapshot.source_node_id,
            &ctx.org_id,
        )
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;
        if changed != 1 {
            return Err(SemanticRecoveryError::Conflict);
        }
        let approver_actor = approval_actor_id(ctx);
        for actor in [
            approver_actor.as_str(),
            candidate_artifact.actor_id.as_deref().unwrap_or(""),
        ] {
            if !actor.is_empty() {
                db_rl::record_run_actor_tx(
                    &mut tx,
                    &snapshot.run_id,
                    &snapshot.source_node_id,
                    "output",
                    actor,
                )
                .await
                .map_err(|_| SemanticRecoveryError::Internal)?;
            }
        }
        record_recovery_impact_tx(&mut tx, &snapshot.run_id, &snapshot.source_node_id, now)
            .await
            .map_err(|_| SemanticRecoveryError::Internal)?;
    }

    let event_id = new_uuid_v7();
    let scrubbed_reason = scrub_secret_shapes(&candidate.reason);
    let mut artifact_pairs: HashMap<String, ResolutionArtifactPair> =
        HashMap::with_capacity(cases_to_resolve.len());

    for (index, item) in cases_to_resolve.iter().enumerate() {
        let occurred_at = now + ChronoDuration::milliseconds(index as i64);
        let pub_payload = json!({
            "eventId": event_id,
            "caseId": item.id,
            "caseRevision": item.revision,
            "runId": item.run_id,
            "sourceNodeId": item.source_node_id,
            "decision": decision,
            "authorityCaseId": candidate_artifact.case_id,
            "candidateArtifactId": candidate_artifact.id,
            "candidateSha256": candidate_artifact.payload_sha256,
            "validationArtifactId": validation_artifact.id,
            "validationSha256": validation_artifact.payload_sha256,
        });
        let (pub_raw, pub_hash) = bounded_recovery_artifact(&pub_payload)
            .map_err(|_| SemanticRecoveryError::ArtifactTooLarge)?;
        let pub_id = stable_semantic_id("rca", &[&item.id, "publication", &pub_hash]);
        let publication = db_sr::insert_recovery_case_artifact_tx(
            &mut tx,
            &pub_id,
            &item.org_id,
            &item.id,
            "publication",
            &pub_raw,
            &pub_hash,
            actor_kind,
            Some(&ctx.user_id),
            occurred_at,
        )
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;

        let verification = if final_state == "accepted_loss" {
            let ver_payload = json!({
                "eventId": event_id,
                "caseId": item.id,
                "runId": item.run_id,
                "sourceNodeId": item.source_node_id,
                "detectorId": item.detector_id,
                "decision": decision,
                "resultState": final_state,
                "deterministicValidationPassed": false,
                "humanLossAcknowledged": true,
                "candidateArtifactId": candidate_artifact.id,
                "validationArtifactId": validation_artifact.id,
                "verifiedAt": occurred_at.to_rfc3339_opts(SecondsFormat::AutoSi, true),
            });
            let (ver_raw, ver_hash) = bounded_recovery_artifact(&ver_payload)
                .map_err(|_| SemanticRecoveryError::ArtifactTooLarge)?;
            let ver_id = stable_semantic_id("rca", &[&item.id, "verification", &ver_hash]);
            let ver_row = db_sr::insert_recovery_case_artifact_tx(
                &mut tx,
                &ver_id,
                &item.org_id,
                &item.id,
                "verification",
                &ver_raw,
                &ver_hash,
                actor_kind,
                Some(&ctx.user_id),
                occurred_at + ChronoDuration::milliseconds(1),
            )
            .await
            .map_err(|_| SemanticRecoveryError::Internal)?;
            Some(ver_row)
        } else {
            None
        };

        artifact_pairs.insert(
            item.id.clone(),
            ResolutionArtifactPair {
                publication,
                verification,
            },
        );
        db_sr::revoke_recovery_approval_grants_tx(&mut tx, &ctx.org_id, &item.id, now)
            .await
            .map_err(|_| SemanticRecoveryError::Internal)?;
    }

    for (index, item) in cases_to_resolve.iter().enumerate() {
        let occurred_at = now + ChronoDuration::milliseconds((index as i64) * 16);
        let pair = artifact_pairs
            .get(&item.id)
            .ok_or(SemanticRecoveryError::Internal)?;
        advance_semantic_resolution_case_tx(
            &mut tx,
            item,
            actor_kind,
            &ctx.user_id,
            &decision,
            &scrubbed_reason,
            &event_id,
            occurred_at,
            &candidate_artifact,
            &validation_artifact,
            pair,
        )
        .await?;
    }

    let remaining =
        db_sr::count_blocking_semantic_recovery_cases_tx(&mut tx, &ctx.org_id, &snapshot.run_id)
            .await
            .map_err(|_| SemanticRecoveryError::Internal)?;
    let resumed = locked_run.status == "waiting" && remaining.open_quarantines == 0;
    let outcome_status = if remaining.open_quarantines > 0 {
        "semantic_quarantined"
    } else if remaining.total_open > 0 {
        "semantic_violation"
    } else if decision == "replace" {
        "semantic_recovering"
    } else {
        "semantic_accepted_loss"
    };

    let updated = db_sr::update_run_semantic_resolution_tx(
        &mut tx,
        resumed,
        outcome_status,
        &snapshot.run_id,
        &ctx.org_id,
        &locked_run.status,
    )
    .await
    .map_err(|_| SemanticRecoveryError::Internal)?;
    if updated != 1 {
        return Err(SemanticRecoveryError::Conflict);
    }

    let event_actor = run_event_actor_of(ctx);
    let mut events = vec![NewRunEventRow {
        id: event_id,
        run_id: snapshot.run_id.clone(),
        org_id: ctx.org_id.clone(),
        node_id: Some(snapshot.source_node_id.clone()),
        event_type: "recovery.semantic_resolved".to_owned(),
        payload: safe_persist_value(
            &json!({
                "caseIds": case_ids,
                "sourceNodeId": snapshot.source_node_id,
                "decision": decision,
                "resumed": resumed,
                "candidateArtifactId": candidate_artifact.id,
                "validationArtifactId": validation_artifact.id,
            }),
            EVENT_PAYLOAD_MAX_BYTES,
        ),
        created_at: now,
        actor: run_event_actor_id(&event_actor).to_owned(),
    }];

    if resumed {
        schedule_downstream_tx(&mut tx, &mut events, &snapshot.run_id, None, now)
            .await
            .map_err(|_| SemanticRecoveryError::Internal)?;
    }

    let audit_id = Uuid::new_v4().to_string();
    let audit_meta = json!({
        "runId": snapshot.run_id,
        "sourceNodeId": snapshot.source_node_id,
        "decision": decision,
        "resumed": resumed,
        "candidateArtifactId": candidate_artifact.id,
        "validationArtifactId": validation_artifact.id,
        "resolvedCaseIds": case_ids,
    });
    insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: Some(&ctx.user_id),
            action: "recovery.semantic_resolved",
            target_type: Some("recovery_case"),
            target_id: Some(case_id),
            metadata: &audit_meta,
        },
    )
    .await
    .map_err(|_| SemanticRecoveryError::Internal)?;

    db_rl::insert_run_events_tx(&mut tx, &events)
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;

    commit_with_events(tx, &events)
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;

    // Post-commit best-effort wake-up matching Go.
    let _ = sqlx::query("SELECT pg_notify('janusly_run_events', $1)")
        .bind(&snapshot.run_id)
        .execute(pool)
        .await;
    after_run_settled(pool, &snapshot.run_id).await;

    Ok(ResolveSemanticOutcomeResult {
        run_id: snapshot.run_id,
        source_node_id: snapshot.source_node_id,
        decision,
        resumed,
        resolved_case_ids: case_ids,
    })
}

#[allow(clippy::too_many_arguments)]
async fn advance_semantic_resolution_case_tx(
    tx: &mut PgConnection,
    item: &RecoveryCaseDetailRow,
    actor_kind: &str,
    actor_id: &str,
    decision: &str,
    reason: &str,
    event_id: &str,
    occurred_at: DateTime<Utc>,
    candidate: &RecoveryCaseArtifactRow,
    validation: &RecoveryCaseArtifactRow,
    artifacts: &ResolutionArtifactPair,
) -> Result<(), SemanticRecoveryError> {
    let targets: Vec<&str> = if decision == "replace" {
        semantic_recovery_replacement_path(&item.state)
            .ok_or(SemanticRecoveryError::Conflict)?
            .to_vec()
    } else {
        vec!["accepted_loss"]
    };

    let mut from = item.state.clone();
    let mut revision = item.revision;
    for (index, to) in targets.iter().enumerate() {
        let step_at = occurred_at + ChronoDuration::milliseconds(index as i64);
        let receipt_reason = if decision == "replace" && index == targets.len() - 1 {
            "Replacement output passed every deterministic detector; terminal verification is monitoring"
        } else {
            reason
        };

        let mut evidence = vec![
            RecoveryCaseEvidenceRef {
                kind: "operator_decision".to_owned(),
                id: event_id.to_owned(),
                sha256: String::new(),
            },
            RecoveryCaseEvidenceRef {
                kind: "run_node".to_owned(),
                id: format!("{}:{}", item.run_id, item.source_node_id),
                sha256: String::new(),
            },
            RecoveryCaseEvidenceRef {
                kind: "publication".to_owned(),
                id: artifacts.publication.id.clone(),
                sha256: artifacts.publication.payload_sha256.clone(),
            },
        ];
        if candidate.case_id == item.id && validation.case_id == item.id {
            evidence.push(RecoveryCaseEvidenceRef {
                kind: "case_artifact".to_owned(),
                id: candidate.id.clone(),
                sha256: candidate.payload_sha256.clone(),
            });
            evidence.push(RecoveryCaseEvidenceRef {
                kind: "validation".to_owned(),
                id: validation.id.clone(),
                sha256: validation.payload_sha256.clone(),
            });
        }
        if decision == "replace" {
            evidence.push(RecoveryCaseEvidenceRef {
                kind: "semantic_detector".to_owned(),
                id: item.detector_id.clone(),
                sha256: String::new(),
            });
        }
        if (*to == "verified_recovered" || *to == "accepted_loss")
            && let Some(ref ver) = artifacts.verification
        {
            evidence.push(RecoveryCaseEvidenceRef {
                kind: "effect".to_owned(),
                id: ver.id.clone(),
                sha256: ver.payload_sha256.clone(),
            });
        }

        let receipt = RecoveryCaseTransitionReceipt {
            case_id: item.id.clone(),
            from: from.clone(),
            to: (*to).to_owned(),
            actor_kind: actor_kind.to_owned(),
            actor_id: actor_id.to_owned(),
            evidence: evidence.clone(),
            reason: receipt_reason.to_owned(),
        };
        if !validate_recovery_case_transition_receipt(&receipt).is_empty() {
            return Err(SemanticRecoveryError::Internal);
        }

        let moved = match db_sr::advance_recovery_case_state_at_revision_tx(
            tx,
            &item.org_id,
            &item.id,
            &from,
            to,
            revision,
            step_at,
            is_recovery_case_terminal_state(to),
        )
        .await
        {
            Ok(Some(row)) => row,
            Ok(None) => return Err(SemanticRecoveryError::Conflict),
            Err(_) => return Err(SemanticRecoveryError::Internal),
        };
        let evidence_json = serde_json::to_string(&evidence).unwrap_or_else(|_| "[]".to_owned());
        let rev_str = revision.to_string();
        let trans_id = stable_semantic_id("sct", &[&item.id, &from, to, &rev_str]);
        let reason_opt = (!receipt_reason.is_empty()).then_some(receipt_reason);
        let inserted = db_sr::insert_recovery_case_transition_tx(
            tx,
            &trans_id,
            &item.org_id,
            &item.id,
            &from,
            to,
            actor_kind,
            Some(actor_id),
            &evidence_json,
            reason_opt,
            step_at,
        )
        .await
        .map_err(|_| SemanticRecoveryError::Internal)?;
        if inserted != 1 {
            return Err(SemanticRecoveryError::Conflict);
        }
        from = (*to).to_owned();
        revision = moved.revision;
    }
    Ok(())
}

/* --------------------- Monitoring Finalization ---------------------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SemanticPublicationBinding {
    case_id: String,
    authority_case_id: String,
    case_revision: i64,
    run_id: String,
    decision: String,
    candidate_artifact_id: String,
    candidate_sha256: String,
    validation_artifact_id: String,
    validation_sha256: String,
}

pub(crate) async fn finalize_semantic_recovery_monitoring_tx(
    tx: &mut PgConnection,
    run_id: &str,
    terminal_status: &str,
    terminal_event_id: &str,
    terminal_at: DateTime<Utc>,
) -> Result<(), &'static str> {
    let (result_state, terminal_success) = match terminal_status {
        "succeeded" => ("verified_recovered", true),
        "failed" | "cancelled" | "timed_out" => ("recurred", false),
        _ => return Err("unsupported semantic verification terminal status"),
    };
    if run_id.is_empty() || terminal_event_id.is_empty() {
        return Err("semantic verification requires run and terminal event ids");
    }
    let header = db_rl::get_run_header_tx(tx, run_id)
        .await
        .map_err(|_| "read semantic verification run")?
        .ok_or("semantic verification run missing")?;
    if header.status != terminal_status {
        return Err("semantic verification run status mismatch");
    }

    let cases = db_sr::lock_monitoring_semantic_recovery_cases_tx(tx, &header.org_id, run_id)
        .await
        .map_err(|_| "lock monitoring semantic recovery cases")?;
    if cases.is_empty() {
        return Ok(());
    }

    db_sr::finalize_run_semantic_recovery_outcome_tx(tx, run_id, &header.org_id, terminal_success)
        .await
        .map_err(|_| "finalize semantic recovery outcome")?;

    for (index, item) in cases.iter().enumerate() {
        let publication = db_sr::get_latest_recovery_case_artifact_by_kind_tx(
            tx,
            &item.org_id,
            &item.id,
            "publication",
        )
        .await
        .map_err(|_| "read semantic publication artifact")?
        .ok_or("semantic publication artifact missing")?;

        let pub_raw = publication
            .payload_json
            .as_ref()
            .map(|j| j.0.get())
            .unwrap_or("");
        let binding: SemanticPublicationBinding =
            serde_json::from_str(pub_raw).map_err(|_| "invalid semantic publication binding")?;
        if binding.case_id != item.id
            || binding.run_id != run_id
            || binding.decision != "replace"
            || binding.authority_case_id.is_empty()
            || binding.case_revision < 1
            || binding.candidate_artifact_id.is_empty()
            || binding.validation_artifact_id.is_empty()
            || !is_lower_hex_sha256(&binding.candidate_sha256)
            || !is_lower_hex_sha256(&binding.validation_sha256)
        {
            return Err("invalid semantic publication binding");
        }

        let verified_at = terminal_at + ChronoDuration::milliseconds((index as i64) * 2 + 1);
        let payload = json!({
            "eventId": terminal_event_id,
            "caseId": item.id,
            "runId": run_id,
            "sourceNodeId": item.source_node_id,
            "detectorId": item.detector_id,
            "decision": "replace",
            "resultState": result_state,
            "terminalStatus": terminal_status,
            "generationBoundTerminalSuccess": terminal_success,
            "deterministicValidationPassed": true,
            "authorityCaseId": binding.authority_case_id,
            "publicationArtifactId": publication.id,
            "publicationSha256": publication.payload_sha256,
            "candidateArtifactId": binding.candidate_artifact_id,
            "candidateSha256": binding.candidate_sha256,
            "validationArtifactId": binding.validation_artifact_id,
            "validationSha256": binding.validation_sha256,
            "verifiedAt": verified_at.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        });
        let (ver_raw, ver_hash) =
            bounded_recovery_artifact(&payload).map_err(|_| "verification artifact too large")?;
        let ver_id = stable_semantic_id("rca", &[&item.id, "verification", &ver_hash]);
        let verification = db_sr::insert_recovery_case_artifact_tx(
            tx,
            &ver_id,
            &item.org_id,
            &item.id,
            "verification",
            &ver_raw,
            &ver_hash,
            "system",
            None,
            verified_at,
        )
        .await
        .map_err(|_| "insert terminal semantic verification")?;

        let reason = if terminal_success {
            "Approved replacement reached generation-bound terminal success".to_owned()
        } else {
            format!(
                "Approved replacement did not reach generation-bound terminal success: {terminal_status}"
            )
        };
        let evidence = vec![
            RecoveryCaseEvidenceRef {
                kind: "run".to_owned(),
                id: run_id.to_owned(),
                sha256: String::new(),
            },
            RecoveryCaseEvidenceRef {
                kind: "run_event".to_owned(),
                id: terminal_event_id.to_owned(),
                sha256: String::new(),
            },
            RecoveryCaseEvidenceRef {
                kind: "publication".to_owned(),
                id: publication.id.clone(),
                sha256: publication.payload_sha256.clone(),
            },
            RecoveryCaseEvidenceRef {
                kind: "effect".to_owned(),
                id: verification.id.clone(),
                sha256: verification.payload_sha256.clone(),
            },
        ];
        let receipt = RecoveryCaseTransitionReceipt {
            case_id: item.id.clone(),
            from: "monitoring".to_owned(),
            to: result_state.to_owned(),
            actor_kind: "system".to_owned(),
            actor_id: String::new(),
            evidence: evidence.clone(),
            reason: reason.clone(),
        };
        if !validate_recovery_case_transition_receipt(&receipt).is_empty() {
            return Err("invalid terminal semantic recovery receipt");
        }

        let transition_at = verified_at + ChronoDuration::milliseconds(1);
        let moved = db_sr::advance_recovery_case_state_at_revision_tx(
            tx,
            &item.org_id,
            &item.id,
            "monitoring",
            result_state,
            item.revision,
            transition_at,
            true,
        )
        .await
        .map_err(|_| "finalize semantic recovery case")?
        .ok_or("semantic recovery case conflict")?;

        let evidence_json = serde_json::to_string(&evidence).unwrap_or_else(|_| "[]".to_owned());
        let rev_str = item.revision.to_string();
        let trans_id = stable_semantic_id("sct", &[&item.id, "monitoring", result_state, &rev_str]);
        let inserted = db_sr::insert_recovery_case_transition_tx(
            tx,
            &trans_id,
            &item.org_id,
            &item.id,
            "monitoring",
            result_state,
            "system",
            None,
            &evidence_json,
            Some(&reason),
            transition_at,
        )
        .await
        .map_err(|_| "insert terminal semantic transition")?;
        if inserted != 1 || moved.state != result_state {
            return Err("semantic recovery case conflict");
        }
    }
    Ok(())
}

/* --------------------- Recovery Impact Helper ----------------------------- */

pub(crate) async fn record_recovery_impact_tx(
    tx: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    recovered_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let Some(node_claim) = db_sr::get_run_node_recovery_claim_tx(tx, run_id, node_id).await? else {
        return Ok(());
    };
    let Some(dead_letter_id) = node_claim
        .recovery_dead_letter_id
        .as_deref()
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    let Some(dlq) =
        db_sr::get_dead_letter_for_impact_tx(tx, dead_letter_id, run_id, node_id).await?
    else {
        return Ok(());
    };
    let Some(detected_at) = dlq.created_at else {
        return Ok(());
    };
    if recovered_at < detected_at {
        return Ok(());
    }
    let downtime_ms = (recovered_at - detected_at).num_milliseconds();

    db_sr::converge_dead_letter_replayed_tx(tx, dead_letter_id, &dlq.org_id, recovered_at).await?;
    let inserted = db_sr::insert_recovery_impact_event_tx(
        tx,
        dead_letter_id,
        &dlq.org_id,
        run_id,
        node_id,
        node_claim.recovery_requested_by.as_deref(),
        recovered_at,
        downtime_ms,
    )
    .await?;
    if inserted == 0 {
        return Ok(());
    }

    if dlq.replay_mode.as_deref().is_none_or(str::is_empty) {
        db_sr::upsert_recovery_impact_rollup_tx(tx, &dlq.org_id, downtime_ms, recovered_at).await?;
    }

    let actor = node_claim
        .recovery_requested_by
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("system");

    if let Some(item) =
        db_sr::find_recovery_item_for_dead_letter_tx(tx, &dlq.org_id, dead_letter_id).await?
        && item.status != "resolved"
    {
        let first_action_at = dlq
            .replay_claimed_at
            .or(dlq.replayed_at)
            .unwrap_or(recovered_at);
        let resolved = db_sr::resolve_recovery_item_from_terminal_tx(
            tx,
            &dlq.org_id,
            &item.id,
            actor,
            recovered_at,
            first_action_at,
            &item.status,
        )
        .await?;
        if resolved > 0 {
            let audit_id = Uuid::new_v4().to_string();
            let meta = json!({
                "before": { "status": item.status },
                "after": { "status": "resolved", "resolutionReason": "sandbox_replay_succeeded" },
                "via": "terminal_recovery",
            });
            insert_audit_log_row_tx(
                tx,
                NewAuditLog {
                    id: &audit_id,
                    org_id: &dlq.org_id,
                    user_id: Some(actor),
                    action: "recovery.item.resolved",
                    target_type: Some("recovery-item"),
                    target_id: Some(&item.id),
                    metadata: &meta,
                },
            )
            .await?;
        }
    }

    if let (Some(pb_id), Some(val_run_id)) = (
        node_claim
            .recovery_playbook_id
            .as_deref()
            .filter(|s| !s.is_empty()),
        node_claim
            .recovery_validation_run_id
            .as_deref()
            .filter(|s| !s.is_empty()),
    ) {
        let recorded =
            db_sr::record_playbook_applied_tx(tx, &dlq.org_id, pb_id, val_run_id, Some(actor))
                .await?;
        if recorded > 0 {
            let audit_id = Uuid::new_v4().to_string();
            let meta = json!({
                "deadLetterId": dead_letter_id,
                "validationRunId": val_run_id,
            });
            insert_audit_log_row_tx(
                tx,
                NewAuditLog {
                    id: &audit_id,
                    org_id: &dlq.org_id,
                    user_id: Some(actor),
                    action: "recovery.playbook.applied",
                    target_type: Some("recovery_playbook"),
                    target_id: Some(pb_id),
                    metadata: &meta,
                },
            )
            .await?;
        }
    }

    Ok(())
}
