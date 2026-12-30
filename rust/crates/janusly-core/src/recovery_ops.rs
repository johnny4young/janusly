use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::grammar::{Scope, evaluate_expression, validate_stored_expression};
use crate::ops_rollout::{
    RECOVERY_QUALIFICATION_DATASET_VERSION, RecoveryAutonomyProfile, RecoveryFailureClass,
    resolve_recovery_autonomy_profile,
};
use crate::workflow::{
    DSL_VERSION, Edge, Node, RecoveryContract, RecoverySemanticFixture, Workflow,
    has_approval_ancestor, is_sensitive_action, node_may_have_effect, parse_workflow,
};
use crate::workflow_validate::{is_platform_node_type, validate_input_value};

/* --------------------- Campaign Closure Effects --------------------------- */

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RerunEffect {
    #[serde(rename = "nodeId")]
    pub node_id: String,
    #[serde(rename = "type")]
    pub node_type: String,
}

fn collect_relatives<'a>(wf: &'a Workflow, node_id: &str, ancestors: bool) -> HashSet<&'a str> {
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in &wf.edges {
        if ancestors {
            adj.entry(e.to.as_str()).or_default().push(e.from.as_str());
        } else {
            adj.entry(e.from.as_str()).or_default().push(e.to.as_str());
        }
    }
    let mut seen = HashSet::new();
    let mut queue = VecDeque::new();
    if let Some(nexts) = adj.get(node_id) {
        for &n in nexts {
            queue.push_back(n);
        }
    }
    while let Some(cur) = queue.pop_front() {
        if !seen.insert(cur) {
            continue;
        }
        if let Some(nexts) = adj.get(cur) {
            for &n in nexts {
                queue.push_back(n);
            }
        }
    }
    seen
}

pub fn closure_effects(wf: &Workflow, node_id: &str) -> Vec<RerunEffect> {
    let mut closure = collect_relatives(wf, node_id, false);
    closure.insert(node_id);
    let mut effects = Vec::new();
    for node in &wf.nodes {
        if closure.contains(node.id.as_str()) && node_may_have_effect(node) {
            effects.push(RerunEffect {
                node_id: node.id.clone(),
                node_type: node.node_type.clone(),
            });
        }
    }
    effects
}

/* --------------------- Playbook Helpers ----------------------------------- */

pub fn js_utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    s.chars().take(max).collect()
}

fn json_deep_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => na.as_f64() == nb.as_f64(),
        (Value::Array(aa), Value::Array(ab)) => {
            aa.len() == ab.len() && aa.iter().zip(ab.iter()).all(|(x, y)| json_deep_eq(x, y))
        }
        (Value::Object(oa), Value::Object(ob)) => {
            oa.len() == ob.len()
                && oa
                    .iter()
                    .all(|(k, v)| ob.get(k).is_some_and(|bv| json_deep_eq(v, bv)))
        }
        _ => a == b,
    }
}

pub fn workflows_equal(a: &Workflow, b: &Workflow) -> bool {
    let Ok(va) = serde_json::to_value(a) else {
        return false;
    };
    let Ok(vb) = serde_json::to_value(b) else {
        return false;
    };
    json_deep_eq(&va, &vb)
}

pub fn workflow_change_count(before: &Workflow, after: &Workflow) -> usize {
    let Ok(Value::Object(left)) = serde_json::to_value(before) else {
        return 0;
    };
    let Ok(Value::Object(right)) = serde_json::to_value(after) else {
        return 0;
    };
    let mut changes = 0usize;
    for (k, v) in &left {
        if k != "nodes" && k != "edges" && !right.get(k).is_some_and(|rv| json_deep_eq(v, rv)) {
            changes += 1;
        }
    }
    for k in right.keys() {
        if k != "nodes" && k != "edges" && !left.contains_key(k) {
            changes += 1;
        }
    }

    fn index_rows<'a>(
        val: Option<&'a Value>,
        id_fn: &dyn Fn(&Map<String, Value>) -> String,
    ) -> HashMap<String, &'a Value> {
        let mut out: HashMap<String, &'a Value> = HashMap::new();
        if let Some(Value::Array(rows)) = val {
            for (pos, raw) in rows.iter().enumerate() {
                let key = raw
                    .as_object()
                    .map(id_fn)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("#{pos}"));
                out.insert(key, raw);
            }
        }
        out
    }
    fn count_rows(a: HashMap<String, &Value>, b: HashMap<String, &Value>) -> usize {
        let mut c = 0usize;
        for (k, v) in &a {
            if !b.get(k).is_some_and(|ov| json_deep_eq(v, ov)) {
                c += 1;
            }
        }
        for k in b.keys() {
            if !a.contains_key(k) {
                c += 1;
            }
        }
        c
    }

    let node_id = |row: &Map<String, Value>| {
        row.get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let edge_id = |row: &Map<String, Value>| {
        let f = row.get("from").and_then(Value::as_str).unwrap_or("");
        let t = row.get("to").and_then(Value::as_str).unwrap_or("");
        format!("{f}\x00{t}")
    };

    changes += count_rows(
        index_rows(left.get("nodes"), &node_id),
        index_rows(right.get("nodes"), &node_id),
    );
    changes += count_rows(
        index_rows(left.get("edges"), &edge_id),
        index_rows(right.get("edges"), &edge_id),
    );
    changes
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestionSafety {
    pub write_side: bool,
    pub approval_required: bool,
    pub approval_present: bool,
}

pub fn compute_suggestion_safety(wf: &Workflow, node_id: &str) -> SuggestionSafety {
    let Some(target) = wf.nodes.iter().find(|n| n.id == node_id) else {
        return SuggestionSafety {
            write_side: true,
            approval_required: true,
            approval_present: false,
        };
    };
    let write_side = is_sensitive_action(target);
    let mut cache = HashMap::new();
    let approval_present = !write_side || has_approval_ancestor(wf, node_id, &mut cache);
    SuggestionSafety {
        write_side,
        approval_required: write_side,
        approval_present,
    }
}

/* --------------------- Semantic Qualification Evaluator ------------------- */

pub const RECOVERY_QUALIFICATION_FAILURE_LIMIT: usize = 20;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticOutcomeViolation {
    pub detector_id: String,
    pub source_node_id: String,
    pub kind: String,
    pub action: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QualificationFailure {
    pub dataset: &'static str,
    pub fixture_id: String,
    pub source_node_id: String,
    pub expected: String,
    pub actual: String,
    pub reason: &'static str,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<SemanticOutcomeViolation>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QualificationSummary {
    pub dataset_version: &'static str,
    pub dataset_digest: String,
    pub mode: &'static str,
    pub status: &'static str,
    pub baseline_case_count: usize,
    pub candidate_case_count: usize,
    pub candidate_assertion_count: usize,
    pub passed_candidate_assertions: usize,
    pub failed_candidate_assertions: usize,
    pub regression_count: usize,
    pub coverage_failure_count: usize,
    pub baseline_dataset_valid: bool,
    pub failures: Vec<QualificationFailure>,
    pub failures_truncated: bool,
}

pub fn to_receipt_summary(mut summary: QualificationSummary) -> QualificationSummary {
    for f in &mut summary.failures {
        f.violations.clear();
    }
    summary
}

fn qualification_contract(wf: &Workflow) -> Option<&RecoveryContract> {
    wf.recovery
        .as_ref()
        .and_then(|r| r.contract.as_ref())
        .filter(|c| c.version == "2")
}

fn fixture_to_canonical_value(f: &RecoverySemanticFixture) -> Value {
    let mut m = Map::new();
    if let Some(ref ctx) = f.context
        && !ctx.is_empty()
    {
        m.insert("context".to_owned(), Value::Object(ctx.clone()));
    }
    m.insert("expected".to_owned(), Value::String(f.expected.clone()));
    m.insert("id".to_owned(), Value::String(f.id.clone()));
    m.insert("output".to_owned(), f.output.clone());
    m.insert(
        "sourceNodeId".to_owned(),
        Value::String(f.source_node_id.clone()),
    );
    Value::Object(m)
}

fn dataset_digest(
    baseline: Option<&[RecoverySemanticFixture]>,
    candidate: Option<&[RecoverySemanticFixture]>,
) -> String {
    let encode_opt = |opt: Option<&[RecoverySemanticFixture]>| match opt {
        None => Value::Null,
        Some([]) => Value::Null,
        Some(list) => Value::Array(list.iter().map(fixture_to_canonical_value).collect()),
    };
    let doc = json!({
        "baseline": encode_opt(baseline),
        "candidate": encode_opt(candidate),
        "version": RECOVERY_QUALIFICATION_DATASET_VERSION,
    });
    let rendered = serde_json::to_string(&doc).unwrap_or_default();
    hex::encode(Sha256::digest(rendered.as_bytes()))
}

fn evaluate_semantic_outcome(
    contract: &RecoveryContract,
    source_node_id: &str,
    output: &Value,
    context: Option<&Map<String, Value>>,
) -> Vec<SemanticOutcomeViolation> {
    if contract.version != "2" {
        return Vec::new();
    }
    let mut ctx_map = context.cloned().unwrap_or_default();
    let mut existing = ctx_map
        .get(source_node_id)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    existing.insert("status".to_owned(), Value::String("succeeded".to_owned()));
    existing.insert("output".to_owned(), output.clone());
    ctx_map.insert(source_node_id.to_owned(), Value::Object(existing));

    let scope = Scope {
        context: Value::Object(ctx_map),
        inputs: Value::Object(Map::new()),
        template_values: None,
        catalog: None,
        catalog_refused: None,
    };

    let mut violations = Vec::new();
    for det in &contract.failure.semantic.detectors {
        if det.source_node_id != source_node_id {
            continue;
        }
        match det.kind.as_str() {
            "expression" => {
                let mut passed = false;
                let mut details = Vec::new();
                let check = validate_stored_expression(&det.pass_when);
                if check.syntax_error() {
                    details.push(check.message);
                } else {
                    match evaluate_expression(&det.pass_when, &scope) {
                        Ok(res) => passed = res,
                        Err(err) => details.push(err),
                    }
                }
                if !passed {
                    violations.push(SemanticOutcomeViolation {
                        detector_id: det.id.clone(),
                        source_node_id: det.source_node_id.clone(),
                        kind: det.kind.clone(),
                        action: det.action.clone(),
                        message: det.message.clone(),
                        details,
                    });
                }
            }
            "schema" => {
                if let Some(ref schema) = det.schema {
                    let mut problems = validate_input_value(schema, output, "$");
                    if !problems.is_empty() {
                        problems.truncate(50);
                        violations.push(SemanticOutcomeViolation {
                            detector_id: det.id.clone(),
                            source_node_id: det.source_node_id.clone(),
                            kind: det.kind.clone(),
                            action: det.action.clone(),
                            message: det.message.clone(),
                            details: problems,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    violations
}

fn evaluate_qualification_fixture(
    contract: &RecoveryContract,
    fixture: &RecoverySemanticFixture,
) -> (String, bool, Vec<SemanticOutcomeViolation>) {
    let covered = contract
        .failure
        .semantic
        .detectors
        .iter()
        .any(|d| d.source_node_id == fixture.source_node_id);
    if !covered {
        return ("uncovered".to_owned(), false, Vec::new());
    }
    let violations = evaluate_semantic_outcome(
        contract,
        &fixture.source_node_id,
        &fixture.output,
        fixture.context.as_ref(),
    );
    let actual = if violations.is_empty() {
        "pass".to_owned()
    } else {
        "violation".to_owned()
    };
    let passed = actual == fixture.expected;
    (actual, passed, violations)
}

pub fn qualify_recovery_candidate(
    baseline: &Workflow,
    candidate: &Workflow,
) -> QualificationSummary {
    let baseline_contract = qualification_contract(baseline);
    let candidate_contract = qualification_contract(candidate);
    let baseline_fixtures =
        baseline_contract.map(|c| c.failure.semantic.evaluation_fixtures.as_slice());
    let candidate_fixtures =
        candidate_contract.map(|c| c.failure.semantic.evaluation_fixtures.as_slice());
    let digest = dataset_digest(baseline_fixtures, candidate_fixtures);

    if baseline_contract.is_none() && candidate_contract.is_none() {
        return QualificationSummary {
            dataset_version: RECOVERY_QUALIFICATION_DATASET_VERSION,
            dataset_digest: digest,
            mode: "not_required",
            status: "not_required",
            baseline_case_count: 0,
            candidate_case_count: 0,
            candidate_assertion_count: 0,
            passed_candidate_assertions: 0,
            failed_candidate_assertions: 0,
            regression_count: 0,
            coverage_failure_count: 0,
            baseline_dataset_valid: true,
            failures: Vec::new(),
            failures_truncated: false,
        };
    }

    let mode = if baseline_contract.is_some() {
        "compare"
    } else {
        "bootstrap"
    };
    let mut failures: Vec<QualificationFailure> = Vec::new();
    let mut total_failures = 0usize;
    let mut regression_count = 0usize;
    let mut coverage_failure_count = 0usize;

    let mut add_failure = |f: QualificationFailure| {
        total_failures += 1;
        if failures.len() < RECOVERY_QUALIFICATION_FAILURE_LIMIT {
            failures.push(f);
        }
    };

    let mut baseline_dataset_valid = true;
    if let Some(bc) = baseline_contract {
        for fixture in &bc.failure.semantic.evaluation_fixtures {
            let violations = evaluate_semantic_outcome(
                bc,
                &fixture.source_node_id,
                &fixture.output,
                fixture.context.as_ref(),
            );
            let actual = if violations.is_empty() {
                "pass"
            } else {
                "violation"
            };
            if actual != fixture.expected {
                baseline_dataset_valid = false;
                add_failure(QualificationFailure {
                    dataset: "baseline",
                    fixture_id: fixture.id.clone(),
                    source_node_id: fixture.source_node_id.clone(),
                    expected: fixture.expected.clone(),
                    actual: actual.to_owned(),
                    reason: "baseline_dataset_invalid",
                    violations,
                });
            }
        }
    }

    let baseline_list = baseline_fixtures.unwrap_or(&[]);
    let candidate_list = candidate_fixtures.unwrap_or(&[]);

    let Some(cc) = candidate_contract else {
        add_failure(QualificationFailure {
            dataset: "candidate",
            fixture_id: "candidate-contract".to_owned(),
            source_node_id: String::new(),
            expected: "pass".to_owned(),
            actual: "uncovered".to_owned(),
            reason: "candidate_contract_missing",
            violations: Vec::new(),
        });
        let truncated = total_failures > failures.len();
        return QualificationSummary {
            dataset_version: RECOVERY_QUALIFICATION_DATASET_VERSION,
            dataset_digest: digest,
            mode,
            status: "failed",
            baseline_case_count: baseline_list.len(),
            candidate_case_count: 0,
            candidate_assertion_count: baseline_list.len(),
            passed_candidate_assertions: 0,
            failed_candidate_assertions: baseline_list.len(),
            regression_count: baseline_list.len(),
            coverage_failure_count: baseline_list.len(),
            baseline_dataset_valid,
            failures,
            failures_truncated: truncated,
        };
    };

    let mut passed_candidate_assertions = 0usize;
    for (dataset, list) in [("baseline", baseline_list), ("candidate", candidate_list)] {
        for fixture in list {
            let (actual, passed, violations) = evaluate_qualification_fixture(cc, fixture);
            if passed {
                passed_candidate_assertions += 1;
                continue;
            }
            let reason = if actual == "uncovered" {
                coverage_failure_count += 1;
                "detector_uncovered"
            } else {
                "expected_mismatch"
            };
            if dataset == "baseline" {
                regression_count += 1;
            }
            add_failure(QualificationFailure {
                dataset,
                fixture_id: fixture.id.clone(),
                source_node_id: fixture.source_node_id.clone(),
                expected: fixture.expected.clone(),
                actual,
                reason,
                violations,
            });
        }
    }

    let candidate_assertion_count = baseline_list.len() + candidate_list.len();
    let failed_candidate_assertions = candidate_assertion_count - passed_candidate_assertions;
    let status = if baseline_dataset_valid && failed_candidate_assertions == 0 {
        "passed"
    } else {
        "failed"
    };
    let truncated = total_failures > failures.len();

    QualificationSummary {
        dataset_version: RECOVERY_QUALIFICATION_DATASET_VERSION,
        dataset_digest: digest,
        mode,
        status,
        baseline_case_count: baseline_list.len(),
        candidate_case_count: candidate_list.len(),
        candidate_assertion_count,
        passed_candidate_assertions,
        failed_candidate_assertions,
        regression_count,
        coverage_failure_count,
        baseline_dataset_valid,
        failures,
        failures_truncated: truncated,
    }
}

/* --------------------- Technical Recovery Autonomy (L4) ------------------- */

pub const TECHNICAL_FAILURE_TERMINAL: &str = "terminal_node_failure";
pub const TECHNICAL_FAILURE_STALLED: &str = "stalled_node";

pub struct TechnicalRecoveryWorkflow {
    pub workflow: Workflow,
    pub workflow_scope: Map<String, Value>,
}

pub fn parse_technical_recovery_workflow(raw: &[u8]) -> Option<TechnicalRecoveryWorkflow> {
    let wf = parse_workflow(raw).ok()?;
    let doc_val: Value = serde_json::from_slice(raw).ok()?;
    let document = doc_val.as_object()?;

    // Optional top-level fields must not be explicit null, and dslVersion must match.
    for name in [
        "dslVersion",
        "id",
        "name",
        "inputs",
        "outputs",
        "templatePolicy",
        "recovery",
    ] {
        if document.get(name).is_some_and(Value::is_null) {
            return None;
        }
    }
    if wf.dsl_version != DSL_VERSION {
        return None;
    }

    let raw_nodes = document.get("nodes")?.as_array()?;
    if raw_nodes.len() != wf.nodes.len() {
        return None;
    }
    for (idx, raw_node) in raw_nodes.iter().enumerate() {
        let obj = raw_node.as_object()?;
        if !is_platform_node_type(&wf.nodes[idx].node_type) {
            return None;
        }
        if obj.get("label").is_some_and(Value::is_null) {
            return None;
        }
        if let Some(cfg) = obj.get("config")
            && !cfg.is_object()
        {
            return None;
        }
    }

    let raw_edges = document.get("edges")?.as_array()?;
    if raw_edges.len() != wf.edges.len() {
        return None;
    }
    for raw_edge in raw_edges {
        let obj = raw_edge.as_object()?;
        for field in ["id", "condition"] {
            if obj.get(field).is_some_and(Value::is_null) {
                return None;
            }
        }
    }

    let mut normalized_metadata: Option<Value> = None;
    if let Some(raw_meta) = document.get("metadata") {
        let obj = raw_meta.as_object()?;
        let mut res = Map::new();
        res.insert("tags".to_owned(), Value::Array(Vec::new()));
        if let Some(desc_v) = obj.get("description") {
            let desc = desc_v.as_str()?;
            res.insert(
                "description".to_owned(),
                Value::String(desc.trim().to_owned()),
            );
        }
        if let Some(tags_v) = obj.get("tags") {
            let arr = tags_v.as_array()?;
            let mut tags = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str()?.trim();
                if s.is_empty() {
                    return None;
                }
                tags.push(Value::String(s.to_owned()));
            }
            res.insert("tags".to_owned(), Value::Array(tags));
        }
        normalized_metadata = Some(Value::Object(res));
    }

    let node_ids: HashSet<&str> = wf.nodes.iter().map(|n| n.id.as_str()).collect();
    if let Some(raw_ui) = document.get("ui") {
        let ui_obj = raw_ui.as_object()?;
        if let Some(raw_pos) = ui_obj.get("positions") {
            let pos_map = raw_pos.as_object()?;
            for (raw_id, pos_v) in pos_map {
                let id = raw_id.trim();
                if id.is_empty() || !node_ids.contains(id) {
                    return None;
                }
                let pos = pos_v.as_object()?;
                for axis in ["x", "y"] {
                    let coord = pos.get(axis)?.as_f64()?;
                    if !coord.is_finite() {
                        return None;
                    }
                }
            }
        }
    }

    if let Some(contract) = wf.recovery.as_ref().and_then(|r| r.contract.as_ref()) {
        for effect in &contract.effects {
            if !node_ids.contains(effect.node_id.as_str()) {
                return None;
            }
        }
    }

    let mut scope = Map::new();
    scope.insert(
        "dslVersion".to_owned(),
        Value::String(wf.dsl_version.clone()),
    );
    if document.contains_key("id") {
        scope.insert("id".to_owned(), Value::String(wf.id.clone()));
    }
    if document.contains_key("name") {
        scope.insert("name".to_owned(), Value::String(wf.name.clone()));
    }
    if let Some(meta) = normalized_metadata {
        scope.insert("metadata".to_owned(), meta);
    }
    if document.contains_key("templatePolicy") {
        scope.insert(
            "templatePolicy".to_owned(),
            Value::String(wf.template_policy.clone()),
        );
    }
    for field in ["inputs", "outputs", "recovery"] {
        if let Some(v) = document.get(field) {
            scope.insert(field.to_owned(), v.clone());
        }
    }

    Some(TechnicalRecoveryWorkflow {
        workflow: wf,
        workflow_scope: scope,
    })
}

fn nodes_equal(a: &Node, b: &Node) -> bool {
    a.id == b.id
        && a.node_type == b.node_type
        && a.label == b.label
        && json_deep_eq(
            &Value::Object(a.config.clone()),
            &Value::Object(b.config.clone()),
        )
}

fn equal_config_without_retry(before: &Map<String, Value>, after: &Map<String, Value>) -> bool {
    let left_len = before.len() - usize::from(before.contains_key("retry"));
    let right_len = after.len() - usize::from(after.contains_key("retry"));
    if left_len != right_len {
        return false;
    }
    for (k, v) in before {
        if k == "retry" {
            continue;
        }
        if !after.get(k).is_some_and(|ov| json_deep_eq(v, ov)) {
            return false;
        }
    }
    true
}

fn equal_technical_edge_sets(left: &[Edge], right: &[Edge]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    fn edge_key(e: &Edge) -> (&str, &str, &str, &str, bool) {
        (
            e.id.as_str(),
            e.from.as_str(),
            e.to.as_str(),
            e.condition.as_str(),
            e.on_error,
        )
    }
    let mut counts: BTreeMap<(&str, &str, &str, &str, bool), usize> = BTreeMap::new();
    for e in left {
        *counts.entry(edge_key(e)).or_default() += 1;
    }
    for e in right {
        let Some(c) = counts.get_mut(&edge_key(e)) else {
            return false;
        };
        if *c == 0 {
            return false;
        }
        *c -= 1;
    }
    true
}

pub fn classify_technical_recovery_repair(
    original: &TechnicalRecoveryWorkflow,
    candidate: &TechnicalRecoveryWorkflow,
    failing_node_id: &str,
) -> &'static str {
    if !json_deep_eq(
        &Value::Object(original.workflow_scope.clone()),
        &Value::Object(candidate.workflow_scope.clone()),
    ) {
        return "";
    }
    let orig_nodes: HashMap<&str, &Node> = original
        .workflow
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n))
        .collect();
    let cand_nodes: HashMap<&str, &Node> = candidate
        .workflow
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n))
        .collect();

    let mut added: Vec<&str> = Vec::new();
    let mut removed: Vec<&str> = Vec::new();
    let mut changed: Vec<&str> = Vec::new();
    for (&id, &node) in &cand_nodes {
        match orig_nodes.get(id) {
            None => added.push(id),
            Some(&prev) if !nodes_equal(prev, node) => changed.push(id),
            _ => {}
        }
    }
    for &id in orig_nodes.keys() {
        if !cand_nodes.contains_key(id) {
            removed.push(id);
        }
    }
    added.sort();
    removed.sort();
    changed.sort();

    let edges_equal =
        equal_technical_edge_sets(&original.workflow.edges, &candidate.workflow.edges);
    if !added.is_empty() || !removed.is_empty() || !edges_equal {
        // Exact single approval insertion before failing_node_id
        if added.len() == 1
            && removed.is_empty()
            && changed.is_empty()
            && orig_nodes.contains_key(failing_node_id)
        {
            let approval = cand_nodes[added[0]];
            let msg_ok = approval
                .config
                .get("message")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if approval.node_type == "approval" && approval.config.len() == 1 && msg_ok {
                let mut expected: Vec<Edge> = original
                    .workflow
                    .edges
                    .iter()
                    .map(|e| {
                        let mut c = e.clone();
                        if c.to == failing_node_id {
                            c.to = approval.id.clone();
                        }
                        c
                    })
                    .collect();
                expected.push(Edge {
                    id: String::new(),
                    from: approval.id.clone(),
                    to: failing_node_id.to_owned(),
                    condition: String::new(),
                    on_error: false,
                });
                if equal_technical_edge_sets(&expected, &candidate.workflow.edges) {
                    return "structural_patch";
                }
            }
        }
        return "";
    }

    if changed.len() != 1 || changed[0] != failing_node_id {
        return "";
    }
    let before = orig_nodes[failing_node_id];
    let after = cand_nodes[failing_node_id];
    if before.node_type != after.node_type
        || before.label != after.label
        || json_deep_eq(
            &Value::Object(before.config.clone()),
            &Value::Object(after.config.clone()),
        )
    {
        return "";
    }
    if equal_config_without_retry(&before.config, &after.config) {
        "retry"
    } else {
        "config_patch"
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TechnicalAutonomyFactor {
    pub id: &'static str,
    pub passed: bool,
    pub reason: &'static str,
    pub actual: Value,
    pub required: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TechnicalRecoveryAutonomyAssessment {
    pub eligible: bool,
    pub failure: &'static str,
    pub repair_class: Option<&'static str>,
    pub policy: RecoveryAutonomyProfile,
    pub validation_evidence_level: &'static str,
    pub minimum_evidence_level: Option<String>,
    pub prior_verified_recoveries: i64,
    pub affected_executions: i64,
    pub factors: Vec<TechnicalAutonomyFactor>,
}

pub struct TechnicalRecoveryAutonomyInput<'a> {
    pub contract: Option<&'a RecoveryContract>,
    pub failure: &'static str,
    pub repair_class: &'static str,
    pub validation_evidence_level: &'a str,
    pub prior_verified_recoveries: i64,
    pub affected_executions: i64,
    pub rollback_ready: bool,
}

fn parse_validation_evidence_level(raw: &str) -> &'static str {
    match raw {
        "static" => "static",
        "writes_skipped" => "writes_skipped",
        "provider_simulated" => "provider_simulated",
        "live_canary" => "live_canary",
        _ => "static",
    }
}

fn evidence_rank(level: &str) -> i32 {
    match level {
        "static" => 0,
        "writes_skipped" => 1,
        "provider_simulated" => 2,
        "live_canary" => 3,
        _ => -1,
    }
}

fn supports_autonomous_recovery(level: &str) -> bool {
    matches!(level, "provider_simulated" | "live_canary")
}

fn factor(
    id: &'static str,
    passed: bool,
    blocked_reason: &'static str,
    actual: Value,
    required: Value,
) -> TechnicalAutonomyFactor {
    TechnicalAutonomyFactor {
        id,
        passed,
        reason: if passed { "ready" } else { blocked_reason },
        actual,
        required,
    }
}

pub fn evaluate_technical_recovery_autonomy(
    input: TechnicalRecoveryAutonomyInput<'_>,
) -> TechnicalRecoveryAutonomyAssessment {
    let evidence_level = parse_validation_evidence_level(input.validation_evidence_level);
    let policy = resolve_recovery_autonomy_profile(
        input.contract,
        RecoveryFailureClass::Technical {
            failure: input.failure,
        },
    );
    let narrow = input.contract.and_then(|c| c.narrow_autonomy.as_ref());
    let minimum = input
        .contract
        .map(|c| c.validation.minimum_evidence_level.clone());

    let policy_ready = policy.level == Some(4)
        && input
            .contract
            .is_some_and(|c| c.approval.production_mutation == "autonomous_level_4");
    let repair_ready = !input.repair_class.is_empty()
        && input
            .contract
            .is_some_and(|c| c.repairs.allowed.iter().any(|r| r == input.repair_class))
        && narrow.is_some_and(|n| {
            n.allowed_repair_classes
                .iter()
                .any(|r| r == input.repair_class)
        });
    let evidence_ready = minimum.as_deref().is_some_and(|m| {
        evidence_rank(evidence_level) >= evidence_rank(m)
            && supports_autonomous_recovery(evidence_level)
    });
    let prior_ready = narrow
        .is_some_and(|n| input.prior_verified_recoveries >= n.minimum_prior_verified_recoveries);
    let blast_ready = narrow.is_some_and(|n| {
        input.affected_executions >= 1 && input.affected_executions <= n.max_affected_executions
    });
    let rollback_ready = narrow.is_some_and(|n| n.rollback_required && input.rollback_ready);
    let mut effect_receipts_ready = input
        .contract
        .is_some_and(|c| c.evidence.required.iter().any(|e| e == "effect_receipt"));
    if effect_receipts_ready
        && let Some(c) = input.contract
        && c.effects
            .iter()
            .any(|e| e.idempotency == "unavailable" || e.receipt == "manual")
    {
        effect_receipts_ready = false;
    }

    let policy_reason = match policy.level {
        None => "policy_unavailable",
        Some(l) if l < 4 => "autonomy_level_below_4",
        _ => "mutation_policy_requires_approval",
    };
    let repair_reason = if input.repair_class.is_empty() {
        "repair_unclassified"
    } else {
        "repair_not_allowlisted"
    };

    let repair_class = (!input.repair_class.is_empty()).then_some(input.repair_class);
    let repair_actual = repair_class
        .map(|r| Value::String(r.to_owned()))
        .unwrap_or(Value::Null);
    let (repair_req, prior_req, blast_req, rollback_req) = match narrow {
        Some(n) => (
            Value::String(n.allowed_repair_classes.join(", ")),
            json!(n.minimum_prior_verified_recoveries),
            json!(n.max_affected_executions),
            json!(n.rollback_required),
        ),
        None => (Value::Null, Value::Null, Value::Null, Value::Null),
    };
    let policy_actual = policy.level.map(|l| json!(l)).unwrap_or(Value::Null);
    let min_req = minimum
        .as_ref()
        .map(|m| Value::String(m.clone()))
        .unwrap_or(Value::Null);

    let factors = vec![
        factor(
            "policy",
            policy_ready,
            policy_reason,
            policy_actual,
            json!(4),
        ),
        factor(
            "repair_scope",
            repair_ready,
            repair_reason,
            repair_actual,
            repair_req,
        ),
        factor(
            "validation_evidence",
            evidence_ready,
            "validation_evidence_insufficient",
            json!(evidence_level),
            min_req,
        ),
        factor(
            "prior_recoveries",
            prior_ready,
            "prior_recoveries_insufficient",
            json!(input.prior_verified_recoveries),
            prior_req,
        ),
        factor(
            "blast_radius",
            blast_ready,
            "blast_radius_exceeded",
            json!(input.affected_executions),
            blast_req,
        ),
        factor(
            "rollback",
            rollback_ready,
            "rollback_unavailable",
            json!(input.rollback_ready),
            rollback_req,
        ),
        factor(
            "effect_receipts",
            effect_receipts_ready,
            "effect_receipts_unsafe",
            json!(effect_receipts_ready),
            json!(true),
        ),
    ];
    let eligible = factors.iter().all(|f| f.passed);

    TechnicalRecoveryAutonomyAssessment {
        eligible,
        failure: input.failure,
        repair_class,
        policy,
        validation_evidence_level: evidence_level,
        minimum_evidence_level: minimum,
        prior_verified_recoveries: input.prior_verified_recoveries,
        affected_executions: input.affected_executions,
        factors,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closure_effects_finds_downstream_writes() {
        let wf = parse_workflow(
            br#"{"nodes":[{"id":"a","type":"noop","config":{}},{"id":"b","type":"http","config":{"url":"https://example.com","method":"POST"}},{"id":"c","type":"noop","config":{}}],"edges":[{"from":"a","to":"b"}]}"#,
        )
        .unwrap();
        let eff = closure_effects(&wf, "a");
        assert_eq!(eff.len(), 1);
        assert_eq!(eff[0].node_id, "b");
        assert!(closure_effects(&wf, "c").is_empty());
    }

    #[test]
    fn qualification_not_required_for_v1_pair() {
        let b = parse_workflow(br#"{"nodes":[{"id":"a","type":"noop","config":{}}],"edges":[]}"#)
            .unwrap();
        let c = parse_workflow(br#"{"nodes":[{"id":"a","type":"noop","config":{}}],"edges":[]}"#)
            .unwrap();
        let q = qualify_recovery_candidate(&b, &c);
        assert_eq!(q.mode, "not_required");
        assert_eq!(q.status, "not_required");
        assert!(q.baseline_dataset_valid);
    }

    #[test]
    fn technical_repair_classifier_distinguishes_retry_and_config_patch() {
        let orig = parse_technical_recovery_workflow(
            br#"{"dslVersion":"1.0","nodes":[{"id":"call","type":"http","config":{"url":"https://example.com"}}],"edges":[]}"#,
        )
        .unwrap();
        let retry = parse_technical_recovery_workflow(
            br#"{"dslVersion":"1.0","nodes":[{"id":"call","type":"http","config":{"url":"https://example.com","retry":{"maxAttempts":3}}}],"edges":[]}"#,
        )
        .unwrap();
        let cfg = parse_technical_recovery_workflow(
            br#"{"dslVersion":"1.0","nodes":[{"id":"call","type":"http","config":{"url":"https://api.example.com"}}],"edges":[]}"#,
        )
        .unwrap();
        assert_eq!(
            classify_technical_recovery_repair(&orig, &retry, "call"),
            "retry"
        );
        assert_eq!(
            classify_technical_recovery_repair(&orig, &cfg, "call"),
            "config_patch"
        );
    }
}
