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
    pub category: &'static str,
    pub description: &'static str,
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

/// Closed 43-key permission catalog for RBAC authorization.
pub const PERMISSION_CATALOG: &[PermissionEntry] = &[
    PermissionEntry {
        key: "workflows.read",
        category: "workflows",
        description: "View workflows + versions + health",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "workflows.write",
        category: "workflows",
        description: "Save / validate / rollback workflows",
        viewer: false,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "runs.read",
        category: "runs",
        description: "View runs and run history",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "runs.start",
        category: "runs",
        description: "Start runs via /start",
        viewer: false,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "runs.cancel",
        category: "runs",
        description: "Cancel an in-flight run",
        viewer: false,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "dlq.read",
        category: "dlq",
        description: "View DLQ entries + clusters",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "dlq.replay",
        category: "dlq",
        description: "Replay a dead-lettered run/node",
        viewer: false,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "recovery.read",
        category: "recovery",
        description: "View recovery metrics + delta",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "recovery.write",
        category: "recovery",
        description: "Submit recovery feedback, manage recovery items (acknowledge / resolve / comment / escalate)",
        viewer: false,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "reports.read",
        category: "reports",
        description: "Download run and value reports",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "reports.deliver",
        category: "reports",
        description: "Deliver run-explain via Slack / GitHub / webhook",
        viewer: false,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "ai.write",
        category: "ai",
        description: "Use AI generate / patch / suggest / explain",
        viewer: false,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "members.read",
        category: "members",
        description: "View members + invitations",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "members.write",
        category: "members",
        description: "Invite, remove, and change member roles",
        viewer: false,
        editor: false,
        admin: true,
    },
    PermissionEntry {
        key: "members.role_set",
        category: "members",
        description: "Change a member's role specifically",
        viewer: false,
        editor: false,
        admin: true,
    },
    PermissionEntry {
        key: "org.config.write",
        category: "org",
        description: "Edit org-level configuration (budget, auth policies, …)",
        viewer: false,
        editor: false,
        admin: true,
    },
    PermissionEntry {
        key: "org.permissions.write",
        category: "org",
        description: "Manage permission catalog overrides + custom roles",
        viewer: false,
        editor: false,
        admin: true,
    },
    PermissionEntry {
        key: "mcp.connections.read",
        category: "mcp",
        description: "View external MCP server connections + cached tool descriptors",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "mcp.connections.write",
        category: "mcp",
        description: "Register / edit / delete external MCP server connections + enable per-tool descriptors",
        viewer: false,
        editor: false,
        admin: true,
    },
    PermissionEntry {
        key: "autohealing.read",
        category: "auto-healing",
        description: "View pending supervised auto-healing decisions",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "autohealing.decide",
        category: "auto-healing",
        description: "Apply or decline a pending auto-healing decision; trigger ad-hoc scans (admin only)",
        viewer: false,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "prompts.read",
        category: "prompts",
        description: "View prompts + versions in the PromptOps registry",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "prompts.write",
        category: "prompts",
        description: "Create prompts, append new versions, pin active version",
        viewer: false,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "credentials.read",
        category: "credentials",
        description: "View credentials + credential / MCP connection health",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "credentials.write",
        category: "credentials",
        description: "Register / edit / delete credentials",
        viewer: false,
        editor: false,
        admin: true,
    },
    PermissionEntry {
        key: "alerts.read",
        category: "alerts",
        description: "View alert policies and recently fired alerts",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "alerts.write",
        category: "alerts",
        description: "Create / edit / delete recovery alerting policies",
        viewer: false,
        editor: false,
        admin: true,
    },
    PermissionEntry {
        key: "upstream.read",
        category: "upstream",
        description: "View upstream health sources + derived status",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "upstream.write",
        category: "upstream",
        description: "Register / edit / delete upstream health sources",
        viewer: false,
        editor: false,
        admin: true,
    },
    PermissionEntry {
        key: "snippets.read",
        category: "snippets",
        description: "View built-in + org-private workflow snippets",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "snippets.write",
        category: "snippets",
        description: "Create / edit / delete org-private workflow snippets",
        viewer: false,
        editor: false,
        admin: true,
    },
    PermissionEntry {
        key: "evals.read",
        category: "evals",
        description: "View + export eval datasets built from recovery decisions",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "evals.write",
        category: "evals",
        description: "Create / delete eval datasets from opted-in recovery feedback",
        viewer: false,
        editor: false,
        admin: true,
    },
    PermissionEntry {
        key: "external-runtimes.read",
        category: "external-runtimes",
        description: "View external runtime connections and read-only lifecycle projections",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "external-runtimes.write",
        category: "external-runtimes",
        description: "Register / edit / delete signed external runtime observers",
        viewer: false,
        editor: false,
        admin: true,
    },
    PermissionEntry {
        key: "triggers.read",
        category: "triggers",
        description: "View structured inbound-trigger events + replay history",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "triggers.ingest",
        category: "triggers",
        description: "Submit a normalized inbound trigger event (relay / forwarder)",
        viewer: false,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "packs.read",
        category: "packs",
        description: "View the solution-pack catalog + per-org dependency hints",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "packs.install",
        category: "packs",
        description: "Install a pack as a draft workflow, run a sandbox sample, or start a recovery drill",
        viewer: false,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "onboarding.read",
        category: "onboarding",
        description: "View own onboarding checklist progress",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "agents.read",
        category: "agents",
        description: "View external agent clients (never their tokens)",
        viewer: true,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "agents.write",
        category: "agents",
        description: "Create, rotate and revoke agent clients within your own permissions",
        viewer: false,
        editor: true,
        admin: true,
    },
    PermissionEntry {
        key: "onboarding.write",
        category: "onboarding",
        description: "Skip or resume own onboarding checklist",
        viewer: true,
        editor: true,
        admin: true,
    },
];

pub const MANDATORY_ADMIN_PERMISSIONS: &[&str] = &["org.permissions.write", "members.write"];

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

pub fn default_permissions_sorted(role: Role) -> Vec<String> {
    let mut keys: Vec<String> = PERMISSION_CATALOG
        .iter()
        .filter(|entry| entry.granted_by_default(role))
        .map(|entry| entry.key.to_owned())
        .collect();
    keys.sort();
    keys
}

/// Applies the self-lockout floor to built-in `admin` overrides; custom roles
/// that inherit admin rank are deliberately not coerced.
pub fn coerce_admin_floor(role_name: &str, permissions: &[String]) -> (Vec<String>, Vec<String>) {
    if role_name != Role::Admin.as_str() {
        return (permissions.to_vec(), Vec::new());
    }
    let mut merged = permissions.to_vec();
    let mut present: HashSet<String> = merged.iter().cloned().collect();
    let mut coerced = Vec::new();
    for &required in MANDATORY_ADMIN_PERMISSIONS {
        if present.insert(required.to_owned()) {
            merged.push(required.to_owned());
            coerced.push(required.to_owned());
        }
    }
    (merged, coerced)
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
    fn coerce_admin_floor_only_applies_to_builtin_admin() {
        let (merged, coerced) = coerce_admin_floor("admin", &["workflows.read".to_owned()]);
        assert_eq!(coerced, vec!["org.permissions.write", "members.write"]);
        assert_eq!(merged.len(), 3);

        let (custom_merged, custom_coerced) =
            coerce_admin_floor("billing_admin", &["workflows.read".to_owned()]);
        assert!(custom_coerced.is_empty());
        assert_eq!(custom_merged, vec!["workflows.read"]);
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
        assert_eq!(
            public_run_event_actor_id("service-token:abcd"),
            "service-token"
        );
        assert_eq!(public_run_event_actor_id("user-123"), "user-123");
    }
}
