use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

use chrono::{DateTime, Duration, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::wire::format_rfc3339_nano;
use crate::workflow::parse_workflow;

pub const MAX_LANE_STEPS: usize = 200;
pub const MAX_EVENTS_PER_SESSION: i64 = 5000;
pub const CLOSING_SLACK: i64 = 50;
pub const MAX_STORED_PER_SESSION: i64 = MAX_EVENTS_PER_SESSION + CLOSING_SLACK;
pub const MAX_DRAFT_AGENTS: usize = 24;
pub const IDLE_AFTER_SECONDS: i64 = 30 * 60;

pub const KIND_AGENT: &str = "external_agent";
pub const KIND_SUBAGENT: &str = "external_subagent";
pub const MAIN_LANE: &str = "main";

pub const STATUS_RUNNING: &str = "running";
pub const STATUS_IDLE: &str = "idle";
pub const STATUS_ENDED: &str = "ended";

pub const TYPE_SUBAGENT_STARTED: &str = "io.janusly.agent.subagent.started";
pub const TYPE_SUBAGENT_STOPPED: &str = "io.janusly.agent.subagent.stopped";
pub const TYPE_TOOL_COMPLETED: &str = "io.janusly.agent.tool.completed";
pub const TOOL_MCP: &str = "mcp";
const JANUSLY_SERVER: &str = "janusly";

#[derive(Debug, Clone)]
pub struct EventRow {
    pub seq: i64,
    pub event_type: String,
    pub agent_id: String,
    pub parent_agent_id: String,
    pub agent_type: String,
    pub tool: String,
    pub tool_kind: String,
    pub mcp_server: String,
    pub status: String,
    pub duration_ms: Option<i64>,
    pub refs_json: Option<String>,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LaneStep {
    #[serde(rename = "type")]
    pub step_type: String,
    pub at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tool: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub agent: String,
    pub index: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Lane {
    pub node_id: String,
    pub kind: String,
    pub parent_id: Option<String>,
    pub agent_type: Option<String>,
    pub live: bool,
    pub steps: Vec<LaneStep>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Totals {
    pub events: usize,
    pub tool_calls: usize,
    pub mcp_calls: usize,
    pub errors: usize,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Refs {
    pub workflow_ids: Vec<String>,
    pub draft_ids: Vec<String>,
    pub run_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Graph {
    pub lanes: Vec<Lane>,
    pub totals: Totals,
    pub live_subagents: usize,
    pub refs: Refs,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Conversion {
    pub total_steps: usize,
    pub convertible_steps: usize,
    pub agents: usize,
    pub mcp_servers: Vec<String>,
    pub convertible: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct WireRefs {
    #[serde(default)]
    workflow_id: Option<String>,
    #[serde(default)]
    draft_id: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
}

pub fn read_status(stored: &str, last_event_at: DateTime<Utc>, now: DateTime<Utc>) -> &'static str {
    if stored == STATUS_ENDED {
        return STATUS_ENDED;
    }
    if now.signed_duration_since(last_event_at) > Duration::seconds(IDLE_AFTER_SECONDS) {
        return STATUS_IDLE;
    }
    STATUS_RUNNING
}

pub fn project(events: &[EventRow]) -> Graph {
    let mut lanes: Vec<Lane> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut totals = Totals::default();
    let mut refs = Refs::default();

    let ensure_lane = |lanes: &mut Vec<Lane>, index: &mut HashMap<String, usize>, raw_id: &str| {
        let agent_id = if raw_id.is_empty() { MAIN_LANE } else { raw_id };
        if let Some(&pos) = index.get(agent_id) {
            return pos;
        }
        let next = if agent_id == MAIN_LANE {
            Lane {
                node_id: MAIN_LANE.to_owned(),
                kind: KIND_AGENT.to_owned(),
                parent_id: None,
                agent_type: None,
                live: false,
                steps: Vec::new(),
                truncated: false,
            }
        } else {
            Lane {
                node_id: agent_id.to_owned(),
                kind: KIND_SUBAGENT.to_owned(),
                parent_id: Some(MAIN_LANE.to_owned()),
                agent_type: None,
                live: false,
                steps: Vec::new(),
                truncated: false,
            }
        };
        let pos = lanes.len();
        index.insert(agent_id.to_owned(), pos);
        lanes.push(next);
        pos
    };

    ensure_lane(&mut lanes, &mut index, MAIN_LANE);

    for event in events {
        totals.events += 1;
        let pos = ensure_lane(&mut lanes, &mut index, &event.agent_id);
        match event.event_type.as_str() {
            TYPE_SUBAGENT_STARTED => {
                let parent_resolved = if !event.parent_agent_id.is_empty()
                    && event.parent_agent_id != event.agent_id
                {
                    if index.contains_key(&event.parent_agent_id) {
                        Some(event.parent_agent_id.clone())
                    } else {
                        Some(MAIN_LANE.to_owned())
                    }
                } else {
                    None
                };
                let target = &mut lanes[pos];
                target.live = true;
                if !event.agent_type.is_empty() {
                    target.agent_type = Some(event.agent_type.clone());
                }
                if let Some(parent) = parent_resolved {
                    target.parent_id = Some(parent);
                }
            }
            TYPE_SUBAGENT_STOPPED => {
                lanes[pos].live = false;
            }
            TYPE_TOOL_COMPLETED => {
                totals.tool_calls += 1;
                if event.tool_kind == TOOL_MCP {
                    totals.mcp_calls += 1;
                }
                if event.status == "error" {
                    totals.errors += 1;
                }
                if let Some(raw) = event.refs_json.as_deref() {
                    collect_refs(&mut refs, raw);
                }
            }
            _ => {}
        }

        let target = &mut lanes[pos];
        if target.steps.len() == MAX_LANE_STEPS {
            target.steps.remove(0);
            target.truncated = true;
        }
        let step_type = event
            .event_type
            .strip_prefix("io.janusly.")
            .unwrap_or(&event.event_type)
            .to_owned();
        target.steps.push(LaneStep {
            step_type,
            at: format_rfc3339_nano(event.at),
            tool: event.tool.clone(),
            status: event.status.clone(),
            agent: event.agent_type.clone(),
            index: event.seq,
        });
    }

    let live_subagents = lanes.iter().filter(|l| l.live).count();
    Graph {
        lanes,
        totals,
        live_subagents,
        refs,
    }
}

fn collect_refs(out: &mut Refs, raw: &str) {
    if raw.is_empty() {
        return;
    }
    let Ok(parsed) = serde_json::from_str::<WireRefs>(raw) else {
        return;
    };
    let push_unique = |list: &mut Vec<String>, value: Option<String>| {
        if let Some(v) = value
            && !v.is_empty()
            && !list.iter().any(|existing| existing == &v)
            && list.len() < 20
        {
            list.push(v);
        }
    };
    push_unique(&mut out.workflow_ids, parsed.workflow_id);
    push_unique(&mut out.draft_ids, parsed.draft_id);
    push_unique(&mut out.run_ids, parsed.run_id);
}

pub fn convertibility(events: &[EventRow]) -> Conversion {
    let mut total_steps = 0usize;
    let mut convertible_steps = 0usize;
    let mut agents: HashMap<&str, usize> = HashMap::new();
    let mut servers: BTreeSet<String> = BTreeSet::new();

    for event in events {
        if event.event_type != TYPE_TOOL_COMPLETED {
            continue;
        }
        total_steps += 1;
        if event.tool_kind != TOOL_MCP || event.mcp_server == JANUSLY_SERVER {
            continue;
        }
        convertible_steps += 1;
        *agents.entry(event.agent_id.as_str()).or_insert(0) += 1;
        if !event.mcp_server.is_empty() {
            servers.insert(event.mcp_server.clone());
        }
    }

    let agent_count = agents.len();
    Conversion {
        total_steps,
        convertible_steps,
        agents: agent_count,
        mcp_servers: servers.into_iter().collect(),
        convertible: agent_count > 0 && agent_count <= MAX_DRAFT_AGENTS,
    }
}

pub const OBSERVED_PLACEHOLDER_PREFIX: &str = "observed_placeholder:";
const MAX_LISTED_TOOLS: usize = 12;
const FORK_JOIN_MAX_BRANCHES: usize = 10;

static PLAIN_OBSERVED_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9 _.-]{0,59}$").expect("valid name regex"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionDraftError {
    NotConvertible,
    TooManyAgents,
}

impl std::fmt::Display for SessionDraftError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConvertible => {
                write!(
                    f,
                    "the session used no MCP tools, so there is nothing to convert"
                )
            }
            Self::TooManyAgents => write!(
                f,
                "the session has more than {MAX_DRAFT_AGENTS} agents that used MCP tools"
            ),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DraftAgent {
    pub node_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub agent_type: String,
    pub tools: Vec<String>,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub suggested_timeout_ms: i64,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

#[derive(Debug, Clone)]
pub struct BuiltSessionDraft {
    pub document: Value,
    pub agents: Vec<DraftAgent>,
    pub mcp_servers: Vec<String>,
    pub placeholders: Vec<String>,
}

pub fn safe_observed_name(observed: &str, fallback: &str) -> String {
    if PLAIN_OBSERVED_NAME_RE.is_match(observed) {
        observed.to_owned()
    } else {
        fallback.to_owned()
    }
}

pub fn suggested_timeout_ms(durations: &[i64]) -> i64 {
    if durations.is_empty() {
        return 0;
    }
    let mut sorted = durations.to_vec();
    sorted.sort_unstable();
    let idx = (sorted.len() * 95 / 100).min(sorted.len() - 1);
    2 * sorted[idx]
}

struct ObservedAgent {
    id: String,
    agent_type: String,
    first: DateTime<Utc>,
    last: DateTime<Utc>,
    tools: Vec<String>,
    durations: Vec<i64>,
}

pub fn build_session_draft(
    workflow_id: &str,
    name: &str,
    events: &[EventRow],
) -> Result<BuiltSessionDraft, SessionDraftError> {
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut types: HashMap<String, String> = HashMap::new();
    let mut agents: Vec<ObservedAgent> = Vec::new();
    let mut servers_set: BTreeSet<String> = BTreeSet::new();

    for event in events {
        if !event.agent_type.is_empty() {
            types.insert(event.agent_id.clone(), event.agent_type.clone());
        }
        if event.event_type != TYPE_TOOL_COMPLETED
            || event.tool_kind != TOOL_MCP
            || event.mcp_server == JANUSLY_SERVER
        {
            continue;
        }
        let idx = match by_id.get(&event.agent_id) {
            Some(&i) => i,
            None => {
                let i = agents.len();
                by_id.insert(event.agent_id.clone(), i);
                agents.push(ObservedAgent {
                    id: event.agent_id.clone(),
                    agent_type: String::new(),
                    first: event.at,
                    last: event.at,
                    tools: Vec::new(),
                    durations: Vec::new(),
                });
                i
            }
        };
        let agent = &mut agents[idx];
        if event.at < agent.first {
            agent.first = event.at;
        }
        if event.at > agent.last {
            agent.last = event.at;
        }
        if !agent.tools.contains(&event.tool) && agent.tools.len() < MAX_LISTED_TOOLS {
            agent.tools.push(event.tool.clone());
        }
        if let Some(d) = event.duration_ms {
            agent.durations.push(d);
        }
        if !event.mcp_server.is_empty() {
            servers_set.insert(event.mcp_server.clone());
        }
    }
    for agent in &mut agents {
        if let Some(t) = types.get(&agent.id) {
            agent.agent_type = t.clone();
        }
    }
    agents.sort_by_key(|a| a.first);

    if agents.is_empty() {
        return Err(SessionDraftError::NotConvertible);
    }
    if agents.len() > MAX_DRAFT_AGENTS {
        return Err(SessionDraftError::TooManyAgents);
    }

    let mut groups: Vec<Vec<&ObservedAgent>> = Vec::new();
    let mut group_end: Option<DateTime<Utc>> = None;
    for agent in &agents {
        let start_new = groups.is_empty()
            || group_end.is_none_or(|end| agent.first >= end)
            || groups
                .last()
                .is_some_and(|g| g.len() == FORK_JOIN_MAX_BRANCHES);
        if start_new {
            groups.push(Vec::new());
            group_end = None;
        }
        if let Some(last) = groups.last_mut() {
            last.push(agent);
        }
        if group_end.is_none_or(|end| agent.last > end) {
            group_end = Some(agent.last);
        }
    }

    let mut nodes: Vec<Value> = Vec::new();
    let mut edges: Vec<Value> = Vec::new();
    let mut draft_agents: Vec<DraftAgent> = Vec::new();
    let mut placeholders: Vec<String> = Vec::new();
    let mut tail = String::new();
    let mut index = 0usize;

    let mut link = |from: &str, to: &str| {
        if !from.is_empty() {
            edges.push(json!({
                "id": format!("{from}_to_{to}"),
                "from": from,
                "to": to,
            }));
        }
    };

    for (group_idx, group) in groups.iter().enumerate() {
        let (fork, join) = if group.len() > 1 {
            let f = format!("fork_{}", group_idx + 1);
            let j = format!("join_{}", group_idx + 1);
            let mut branches = Vec::with_capacity(group.len());
            let mut sources = Map::new();
            for offset in 0..group.len() {
                let label = format!("agent_{}", index + offset + 1);
                branches.push(json!({ "label": label }));
                sources.insert(label.clone(), Value::String(label));
            }
            nodes.push(json!({
                "id": f,
                "type": "parallel_fork",
                "label": "Run in parallel",
                "config": { "branches": branches },
            }));
            link(&tail, &f);
            nodes.push(json!({
                "id": j,
                "type": "join",
                "label": "Wait for all",
                "config": { "sources": sources },
            }));
            (f, j)
        } else {
            (String::new(), String::new())
        };

        for agent in group {
            index += 1;
            let node_id = format!("agent_{index}");
            let label = safe_observed_name(&agent.agent_type, &format!("Agent {index}"));
            let goal_path = format!("/nodes/{node_id}/config/goal");
            nodes.push(json!({
                "id": node_id,
                "type": "agent",
                "label": label,
                "config": {
                    "goal": format!("{OBSERVED_PLACEHOLDER_PREFIX} say what this agent must achieve."),
                },
            }));
            placeholders.push(goal_path);
            draft_agents.push(DraftAgent {
                node_id: node_id.clone(),
                agent_type: agent.agent_type.clone(),
                tools: agent.tools.clone(),
                suggested_timeout_ms: suggested_timeout_ms(&agent.durations),
            });
            if !fork.is_empty() {
                link(&fork, &node_id);
                link(&node_id, &join);
            } else {
                link(&tail, &node_id);
                tail = node_id;
            }
        }
        if !join.is_empty() {
            tail = join;
        }
    }

    placeholders.push("/outputs/result".to_owned());
    let doc = json!({
        "dslVersion": "1.0",
        "id": workflow_id,
        "name": name,
        "metadata": {
            "description": "Drafted from an observed agent session. A starting point, not a replay.",
            "tags": [],
        },
        "nodes": nodes,
        "edges": edges,
        "outputs": {
            "result": format!("{OBSERVED_PLACEHOLDER_PREFIX} declare what a successful run returns."),
        },
    });
    let raw = serde_json::to_vec(&doc).map_err(|_| SessionDraftError::NotConvertible)?;
    if parse_workflow(&raw).is_err() {
        return Err(SessionDraftError::NotConvertible);
    }

    Ok(BuiltSessionDraft {
        document: doc,
        agents: draft_agents,
        mcp_servers: servers_set.into_iter().collect(),
        placeholders,
    })
}

pub fn workflow_draft_digest(base_version_id: &str, document: &[u8], fixtures: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(base_version_id.as_bytes());
    hasher.update(b"\n");
    hasher.update(document);
    hasher.update(b"\n");
    hasher.update(fixtures);
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn base_event(seq: i64, event_type: &str) -> EventRow {
        EventRow {
            seq,
            event_type: event_type.to_owned(),
            agent_id: String::new(),
            parent_agent_id: String::new(),
            agent_type: String::new(),
            tool: String::new(),
            tool_kind: String::new(),
            mcp_server: String::new(),
            status: String::new(),
            duration_ms: None,
            refs_json: None,
            at: Utc
                .with_ymd_and_hms(2026, 12, 1, 12, 0, seq as u32 % 60)
                .unwrap(),
        }
    }

    #[test]
    fn read_status_transitions() {
        let base = Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap();
        assert_eq!(
            read_status("ended", base, base + Duration::hours(2)),
            "ended"
        );
        assert_eq!(
            read_status("running", base, base + Duration::minutes(30)),
            "running"
        );
        assert_eq!(
            read_status("running", base, base + Duration::seconds(30 * 60 + 1)),
            "idle"
        );
    }

    #[test]
    fn project_tracks_lanes_totals_refs_and_truncation() {
        let mut e1 = base_event(1, TYPE_SUBAGENT_STARTED);
        e1.agent_id = "sub-1".to_owned();
        e1.agent_type = "researcher".to_owned();
        e1.parent_agent_id = "unknown-parent".to_owned();

        let mut e2 = base_event(2, TYPE_TOOL_COMPLETED);
        e2.agent_id = "sub-1".to_owned();
        e2.tool = "stripe.refund.list".to_owned();
        e2.tool_kind = TOOL_MCP.to_owned();
        e2.mcp_server = "stripe".to_owned();
        e2.status = "error".to_owned();
        e2.refs_json = Some(r#"{"workflowId":"wf-1","runId":"run-1"}"#.to_owned());

        let mut e3 = base_event(3, TYPE_SUBAGENT_STARTED);
        e3.agent_id = "sub-2".to_owned();
        e3.parent_agent_id = "sub-1".to_owned();

        let mut e4 = base_event(4, TYPE_SUBAGENT_STOPPED);
        e4.agent_id = "sub-1".to_owned();
        e4.status = "ok".to_owned();

        let graph = project(&[e1, e2, e3, e4]);
        assert_eq!(graph.lanes.len(), 3);
        assert_eq!(graph.lanes[0].node_id, "main");
        assert_eq!(graph.lanes[1].node_id, "sub-1");
        assert_eq!(graph.lanes[1].parent_id.as_deref(), Some("main"));
        assert_eq!(graph.lanes[1].agent_type.as_deref(), Some("researcher"));
        assert!(!graph.lanes[1].live);
        assert_eq!(graph.lanes[2].node_id, "sub-2");
        assert_eq!(graph.lanes[2].parent_id.as_deref(), Some("sub-1"));
        assert!(graph.lanes[2].live);
        assert_eq!(graph.live_subagents, 1);
        assert_eq!(graph.totals.events, 4);
        assert_eq!(graph.totals.tool_calls, 1);
        assert_eq!(graph.totals.mcp_calls, 1);
        assert_eq!(graph.totals.errors, 1);
        assert_eq!(graph.refs.workflow_ids, vec!["wf-1"]);
        assert_eq!(graph.refs.run_ids, vec!["run-1"]);

        // 205 events on main triggers ring-buffer truncation to 200.
        let many: Vec<EventRow> = (1..=205)
            .map(|i| base_event(i, "io.janusly.agent.prompt.submitted"))
            .collect();
        let big = project(&many);
        assert!(big.lanes[0].truncated);
        assert_eq!(big.lanes[0].steps.len(), MAX_LANE_STEPS);
        assert_eq!(big.lanes[0].steps[0].index, 6);
        assert_eq!(big.lanes[0].steps[199].index, 205);
    }

    #[test]
    fn convertibility_ignores_builtin_and_janusly_mcp() {
        let mut builtin = base_event(1, TYPE_TOOL_COMPLETED);
        builtin.tool = "bash".to_owned();
        builtin.tool_kind = "builtin".to_owned();

        let mut janusly_mcp = base_event(2, TYPE_TOOL_COMPLETED);
        janusly_mcp.tool = "drafts.save".to_owned();
        janusly_mcp.tool_kind = TOOL_MCP.to_owned();
        janusly_mcp.mcp_server = "janusly".to_owned();

        let mut slack = base_event(3, TYPE_TOOL_COMPLETED);
        slack.agent_id = "main".to_owned();
        slack.tool = "slack.post_message".to_owned();
        slack.tool_kind = TOOL_MCP.to_owned();
        slack.mcp_server = "slack".to_owned();

        let mut stripe = base_event(4, TYPE_TOOL_COMPLETED);
        stripe.agent_id = "main".to_owned();
        stripe.tool = "stripe.refund.list".to_owned();
        stripe.tool_kind = TOOL_MCP.to_owned();
        stripe.mcp_server = "stripe".to_owned();

        let events = vec![builtin, janusly_mcp, slack, stripe];
        let conv = convertibility(&events);
        assert_eq!(conv.total_steps, 4);
        assert_eq!(conv.convertible_steps, 2);
        assert_eq!(conv.agents, 1);
        assert_eq!(conv.mcp_servers, vec!["slack", "stripe"]);
        assert!(conv.convertible);

        let draft = build_session_draft("wf_test", "Observed session", &events).unwrap();
        assert_eq!(draft.agents.len(), 1);
        assert_eq!(draft.agents[0].node_id, "agent_1");
        assert_eq!(draft.mcp_servers, vec!["slack", "stripe"]);
        assert_eq!(
            draft.placeholders,
            vec!["/nodes/agent_1/config/goal", "/outputs/result"]
        );
        let digest = workflow_draft_digest("", br#"{"id":"wf_test"}"#, b"[]");
        assert_eq!(digest.len(), 64);
    }
}
