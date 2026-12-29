use std::collections::HashSet;
use std::sync::LazyLock;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use regex::Regex;
use sha2::{Digest, Sha256};

pub const TOKEN_PREFIX: &str = "jly_agent_";
const TOKEN_SECRET_BYTES: usize = 32;

pub const DEFAULT_EXPIRY_DAYS: i32 = 30;
pub const MAX_EXPIRY_DAYS: i32 = 90;
pub const DEFAULT_RATE_PER_MINUTE: i32 = 120;
pub const MAX_RATE_PER_MINUTE: i32 = 600;
pub const MAX_SCOPE_WORKFLOW_IDS: usize = 100;
pub const MAX_SCOPE_TAGS: usize = 20;
pub const MAX_GATE_TOOLS: usize = 20;
pub const DEFAULT_ESCALATE_AFTER_SECONDS: i32 = 60;
pub const MIN_ESCALATE_AFTER_SECONDS: i32 = 10;
pub const MAX_ESCALATE_AFTER_SECONDS: i32 = 270;

static GATE_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.:-]{1,199}\*?$").expect("valid gate regex"));

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    Read,
    Propose,
    Test,
    Publish,
    Operate,
    Report,
}

pub const ALL_CAPABILITIES: &[Capability] = &[
    Capability::Read,
    Capability::Propose,
    Capability::Test,
    Capability::Publish,
    Capability::Operate,
    Capability::Report,
];

impl Capability {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Propose => "propose",
            Self::Test => "test",
            Self::Publish => "publish",
            Self::Operate => "operate",
            Self::Report => "report",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "read" => Some(Self::Read),
            "propose" => Some(Self::Propose),
            "test" => Some(Self::Test),
            "publish" => Some(Self::Publish),
            "operate" => Some(Self::Operate),
            "report" => Some(Self::Report),
            _ => None,
        }
    }

    pub const fn tools(self) -> &'static [&'static str] {
        match self {
            Self::Read => &[
                "agent.info",
                "catalog.describe",
                "catalog.list_types",
                "catalog.lookup",
                "workflows.list",
                "workflows.get",
                "workflows.assure",
                "workflows.validate",
                "runs.list",
                "runs.status",
                "runs.inspect",
                "runs.output",
                "dlq.list",
                "operations.brief",
                "recovery.cases.inspect",
                "drafts.get",
                "drafts.list",
                "qualifications.get",
                "publish.status",
            ],
            Self::Propose => &["drafts.save", "credentials.request", "sessions.to_draft"],
            Self::Test => &["workflows.test", "workflows.qualify"],
            Self::Publish => &["workflows.publish"],
            Self::Operate => &[
                "runs.start",
                "runs.cancel",
                "dlq.redrive",
                "workflows.rollback",
                "workflows.deactivate",
                "workflows.reactivate",
                "workflows.pause",
                "workflows.resume",
                "recovery.cases.diagnose",
                "recovery.cases.validate",
                "recovery.cases.apply",
            ],
            Self::Report => &[],
        }
    }

    pub const fn permissions(self) -> &'static [&'static str] {
        match self {
            Self::Read => &[
                "workflows.read",
                "runs.read",
                "dlq.read",
                "recovery.read",
                "credentials.read",
            ],
            Self::Propose => &["workflows.write"],
            Self::Test => &["runs.start"],
            Self::Publish => &["workflows.write"],
            Self::Operate => &[
                "runs.start",
                "runs.cancel",
                "dlq.replay",
                "workflows.write",
                "recovery.write",
            ],
            Self::Report => &[],
        }
    }
}

pub fn mcp_write_permission(tool: &str) -> Option<&'static str> {
    match tool {
        "workflows.save"
        | "workflows.publish"
        | "workflows.rollback"
        | "workflows.deactivate"
        | "workflows.reactivate"
        | "workflows.pause"
        | "workflows.resume" => Some("workflows.write"),
        "runs.start" => Some("runs.start"),
        "runs.cancel" => Some("runs.cancel"),
        "dlq.redrive" => Some("dlq.replay"),
        "recovery.cases.diagnose" | "recovery.cases.validate" | "recovery.cases.apply" => {
            Some("recovery.write")
        }
        _ => None,
    }
}

/// Validates, deduplicates, and orders a capability ceiling. `read` is always included.
pub fn parse_capabilities(values: &[String]) -> Result<Vec<Capability>, &'static str> {
    let mut seen = HashSet::new();
    seen.insert(Capability::Read);
    for raw in values {
        let Some(cap) = Capability::parse(raw) else {
            return Err("unknown capability");
        };
        seen.insert(cap);
    }
    let out = ALL_CAPABILITIES
        .iter()
        .copied()
        .filter(|c| seen.contains(c))
        .collect();
    Ok(out)
}

pub fn ceiling_permissions(capabilities: &[Capability]) -> HashSet<&'static str> {
    let mut out = HashSet::new();
    for cap in capabilities {
        for &perm in cap.permissions() {
            out.insert(perm);
        }
    }
    out
}

pub fn ceiling_tools_sorted(capabilities: &[Capability]) -> Vec<&'static str> {
    let mut set = HashSet::new();
    for cap in capabilities {
        for &tool in cap.tools() {
            set.insert(tool);
        }
    }
    let mut list: Vec<&'static str> = set.into_iter().collect();
    list.sort_unstable();
    list
}

pub fn write_tools_for_capabilities(capabilities: &[Capability]) -> Vec<&'static str> {
    let mut writes: Vec<&'static str> = ceiling_tools_sorted(capabilities)
        .into_iter()
        .filter(|tool| mcp_write_permission(tool).is_some())
        .collect();
    writes.sort_unstable();
    writes
}

pub fn missing_permissions(
    capabilities: &[Capability],
    held: Option<&HashSet<String>>,
) -> Vec<String> {
    let mut missing: Vec<String> = ceiling_permissions(capabilities)
        .into_iter()
        .filter(|perm| !held.is_some_and(|set| set.contains(*perm)))
        .map(str::to_owned)
        .collect();
    missing.sort();
    missing
}

pub struct GeneratedToken {
    pub token: String,
    pub digest: Vec<u8>,
    pub last4: String,
}

pub fn generate_token() -> GeneratedToken {
    let mut secret = [0u8; TOKEN_SECRET_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut secret);
    let token = format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(secret));
    let digest = token_digest(&token);
    let last4 = token[token.len() - 4..].to_owned();
    GeneratedToken {
        token,
        digest,
        last4,
    }
}

pub fn token_digest(token: &str) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hasher.finalize().to_vec()
}

pub fn is_valid_gate_pattern(pattern: &str) -> bool {
    GATE_PATTERN.is_match(pattern)
}

pub fn is_well_formed_token(token: &str) -> bool {
    if token.len() != TOKEN_PREFIX.len() + 43 || !token.starts_with(TOKEN_PREFIX) {
        return false;
    }
    URL_SAFE_NO_PAD.decode(&token[TOKEN_PREFIX.len()..]).is_ok()
}

pub fn gate_matches(patterns: &[String], tool: &str) -> bool {
    for pattern in patterns {
        if let Some(prefix) = pattern.strip_suffix('*') {
            if tool.starts_with(prefix) {
                return true;
            }
        } else if pattern == tool {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_format_and_digest_match_go_contract() {
        let issued = generate_token();
        assert!(issued.token.starts_with(TOKEN_PREFIX));
        assert_eq!(issued.token.len(), TOKEN_PREFIX.len() + 43);
        assert_eq!(issued.digest.len(), 32);
        assert_eq!(issued.last4, &issued.token[issued.token.len() - 4..]);
        assert_eq!(token_digest(&issued.token), issued.digest);
    }

    #[test]
    fn capabilities_always_include_read_and_preserve_order() {
        let parsed = parse_capabilities(&["operate".to_owned(), "test".to_owned()]).unwrap();
        assert_eq!(
            parsed,
            vec![Capability::Read, Capability::Test, Capability::Operate]
        );
        assert!(parse_capabilities(&["bogus".to_owned()]).is_err());

        let writes = write_tools_for_capabilities(&[Capability::Publish]);
        assert_eq!(writes, vec!["workflows.publish"]);
        assert!(write_tools_for_capabilities(&[Capability::Read]).is_empty());
    }
}
