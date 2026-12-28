use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::wire::format_rfc3339_nano_go;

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
                let parent_resolved =
                    if !event.parent_agent_id.is_empty() && event.parent_agent_id != event.agent_id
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
            at: format_rfc3339_nano_go(event.at),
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
            at: Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, seq as u32 % 60).unwrap(),
        }
    }

    #[test]
    fn read_status_transitions() {
        let base = Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap();
        assert_eq!(read_status("ended", base, base + Duration::hours(2)), "ended");
        assert_eq!(read_status("running", base, base + Duration::minutes(30)), "running");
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

        let conv = convertibility(&[builtin, janusly_mcp, slack, stripe]);
        assert_eq!(conv.total_steps, 4);
        assert_eq!(conv.convertible_steps, 2);
        assert_eq!(conv.agents, 1);
        assert_eq!(conv.mcp_servers, vec!["slack", "stripe"]);
        assert!(conv.convertible);
    }
}
