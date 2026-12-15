import type { SettingsAccess } from '../settings-sections'

/** A built-in admin holding the whole permission catalog. */
export const ADMIN_ACCESS = {
  roleBase: 'admin',
  permissions: [
    'agents.read', 'agents.write', 'ai.write', 'alerts.read', 'alerts.write', 'autohealing.decide',
    'autohealing.read', 'credentials.read', 'credentials.write', 'dlq.read', 'dlq.replay', 'evals.read',
    'evals.write', 'external-runtimes.read', 'external-runtimes.write', 'mcp.connections.read',
    'mcp.connections.write', 'members.read', 'members.role_set', 'members.write', 'onboarding.read',
    'onboarding.write', 'org.config.write', 'org.permissions.write', 'packs.install', 'packs.read',
    'prompts.read', 'prompts.write', 'recovery.read', 'recovery.write', 'reports.deliver', 'reports.read',
    'runs.cancel', 'runs.read', 'runs.start', 'snippets.read', 'snippets.write', 'triggers.ingest',
    'triggers.read', 'upstream.read', 'upstream.write', 'workflows.read', 'workflows.write',
  ],
} as const satisfies SettingsAccess
