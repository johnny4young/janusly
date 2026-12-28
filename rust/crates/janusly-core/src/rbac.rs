use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    JanuslySession,
    Supabase,
    ServiceToken,
    DevHeaders,
    Agent,
}

impl Mode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::JanuslySession => "janusly-session",
            Self::Supabase => "supabase",
            Self::ServiceToken => "service-token",
            Self::DevHeaders => "dev-headers",
            Self::Agent => "agent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    Web,
    Mcp,
    Service,
    Dev,
    Sso,
}

impl Source {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Mcp => "mcp",
            Self::Service => "service",
            Self::Dev => "dev",
            Self::Sso => "sso",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Viewer = 1,
    Editor = 2,
    Admin = 3,
}

impl Role {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "viewer" => Some(Self::Viewer),
            "editor" => Some(Self::Editor),
            "admin" => Some(Self::Admin),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Editor => "editor",
            Self::Admin => "admin",
        }
    }

    pub const fn rank(self) -> u8 {
        self as u8
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRole {
    pub name: String,
    pub inherits_from: Role,
}

pub struct PermissionEntry {
    pub key: &'static str,
    pub viewer: bool,
    pub editor: bool,
    pub admin: bool,
}

impl PermissionEntry {
    pub const fn granted_by_default(&self, role: Role) -> bool {
        match role {
            Role::Viewer => self.viewer,
            Role::Editor => self.editor,
            Role::Admin => self.admin,
        }
    }
}

/// Closed 43-key permission catalog matching `internal/auth/catalog.go`.
pub const PERMISSION_CATALOG: &[PermissionEntry] = &[
    PermissionEntry { key: "workflows.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "workflows.write", viewer: false, editor: true, admin: true },
    PermissionEntry { key: "runs.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "runs.start", viewer: false, editor: true, admin: true },
    PermissionEntry { key: "runs.cancel", viewer: false, editor: true, admin: true },
    PermissionEntry { key: "dlq.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "dlq.replay", viewer: false, editor: true, admin: true },
    PermissionEntry { key: "recovery.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "recovery.write", viewer: false, editor: true, admin: true },
    PermissionEntry { key: "reports.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "reports.deliver", viewer: false, editor: true, admin: true },
    PermissionEntry { key: "ai.write", viewer: false, editor: true, admin: true },
    PermissionEntry { key: "members.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "members.write", viewer: false, editor: false, admin: true },
    PermissionEntry { key: "members.role_set", viewer: false, editor: false, admin: true },
    PermissionEntry { key: "org.config.write", viewer: false, editor: false, admin: true },
    PermissionEntry { key: "org.permissions.write", viewer: false, editor: false, admin: true },
    PermissionEntry { key: "mcp.connections.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "mcp.connections.write", viewer: false, editor: false, admin: true },
    PermissionEntry { key: "autohealing.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "autohealing.decide", viewer: false, editor: true, admin: true },
    PermissionEntry { key: "prompts.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "prompts.write", viewer: false, editor: true, admin: true },
    PermissionEntry { key: "credentials.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "credentials.write", viewer: false, editor: false, admin: true },
    PermissionEntry { key: "alerts.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "alerts.write", viewer: false, editor: false, admin: true },
    PermissionEntry { key: "upstream.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "upstream.write", viewer: false, editor: false, admin: true },
    PermissionEntry { key: "snippets.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "snippets.write", viewer: false, editor: false, admin: true },
    PermissionEntry { key: "evals.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "evals.write", viewer: false, editor: false, admin: true },
    PermissionEntry { key: "external-runtimes.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "external-runtimes.write", viewer: false, editor: false, admin: true },
    PermissionEntry { key: "triggers.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "triggers.ingest", viewer: false, editor: true, admin: true },
    PermissionEntry { key: "packs.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "packs.install", viewer: false, editor: true, admin: true },
    PermissionEntry { key: "onboarding.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "agents.read", viewer: true, editor: true, admin: true },
    PermissionEntry { key: "agents.write", viewer: false, editor: true, admin: true },
    PermissionEntry { key: "onboarding.write", viewer: true, editor: true, admin: true },
];

pub fn is_permission(key: &str) -> bool {
    PERMISSION_CATALOG.iter().any(|entry| entry.key == key)
}

pub fn default_permissions_for_role(role: Role) -> HashSet<String> {
    PERMISSION_CATALOG
        .iter()
        .filter(|entry| entry.granted_by_default(role))
        .map(|entry| entry.key.to_owned())
        .collect()
}

pub const ACTOR_PERSON: &str = "person";
pub const ACTOR_AGENT: &str = "agent";
pub const ACTOR_AGENT_STEP: &str = "agent_step";
pub const ACTOR_AI: &str = "ai";
pub const ACTOR_SYSTEM: &str = "system";
pub const JANUSLY_AI_ACTOR_ID: &str = "ai:janusly";
pub const JANUSLY_AI_NAME: &str = "Janusly AI";
const STDIO_OPERATOR_ACTOR_ID: &str = "mcp";
const AGENT_STEP_PREFIX: &str = "agent-step:";
const SERVICE_TOKEN_ACTOR: &str = "service-token";

pub fn actor_kind_of(id: &str) -> &'static str {
    if id.starts_with("agent:") {
        ACTOR_AGENT
    } else if id.starts_with("ai:") {
        ACTOR_AI
    } else if id.is_empty()
        || id == STDIO_OPERATOR_ACTOR_ID
        || id.starts_with("system:")
        || id.starts_with("service-token:")
    {
        ACTOR_SYSTEM
    } else {
        ACTOR_PERSON
    }
}

pub fn run_event_actor_kind_of(id: &str) -> &'static str {
    if id.starts_with(AGENT_STEP_PREFIX) {
        ACTOR_AGENT_STEP
    } else {
        actor_kind_of(id)
    }
}

pub fn public_run_event_actor_id(id: &str) -> String {
    if id.starts_with("service-token:") {
        SERVICE_TOKEN_ACTOR.to_owned()
    } else {
        id.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_catalog_has_43_unique_entries() {
        assert_eq!(PERMISSION_CATALOG.len(), 43);
        let unique: HashSet<&str> = PERMISSION_CATALOG.iter().map(|e| e.key).collect();
        assert_eq!(unique.len(), 43);
    }

    #[test]
    fn actor_classification_matches_domain_rules() {
        assert_eq!(actor_kind_of("agent:cli-1"), ACTOR_AGENT);
        assert_eq!(actor_kind_of("ai:janusly"), ACTOR_AI);
        assert_eq!(actor_kind_of("system:engine"), ACTOR_SYSTEM);
        assert_eq!(actor_kind_of("service-token:abcd"), ACTOR_SYSTEM);
        assert_eq!(actor_kind_of(""), ACTOR_SYSTEM);
        assert_eq!(actor_kind_of("mcp"), ACTOR_SYSTEM);
        assert_eq!(actor_kind_of("user-123"), ACTOR_PERSON);
        assert_eq!(run_event_actor_kind_of("agent-step:n1"), ACTOR_AGENT_STEP);
        assert_eq!(public_run_event_actor_id("service-token:abcd"), "service-token");
        assert_eq!(public_run_event_actor_id("user-123"), "user-123");
    }
}
