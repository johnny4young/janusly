import { OPERATIONS_SUB_SECTIONS, type OpsSection } from './components/operations-section-bus'
import type { SessionOrganization } from './identity-context'

/** An unknown permission list (the session is still loading) grants nothing. */
export function hasPermission(permissions: readonly string[] | undefined, permission: string): boolean {
  return permissions?.includes(permission) ?? false
}

export type RoleRank = NonNullable<SessionOrganization['roleBase']>

/** The viewer's grants in the current organization, as the session reports them. */
export type SettingsAccess = {
  roleBase: RoleRank | null
  permissions: readonly string[]
}

const ROLE_RANK: Record<RoleRank, number> = { viewer: 1, editor: 2, admin: 3 }

/**
 * Mirrors a server route gate: the role's base rank and the permission are both
 * required, since a custom role can hold a permission above its inherited rank.
 */
export function canUseGate(access: SettingsAccess | null | undefined, role: RoleRank, permission: string): boolean {
  if (!access?.roleBase) return false
  return ROLE_RANK[access.roleBase] >= ROLE_RANK[role] && access.permissions.includes(permission)
}

type RouteGate = readonly [role: RoleRank, permission: string]

// A section opens when one of its panels can render: each entry is that panel's server gate.
const SETTINGS_SECTION_GATES: Record<OpsSection, readonly RouteGate[]> = {
  organization: [['viewer', 'recovery.read'], ['viewer', 'workflows.read'], ['admin', 'org.config.write']],
  reliability: [['viewer', 'alerts.read'], ['viewer', 'upstream.read'], ['viewer', 'dlq.read']],
  // Connections also hands off to Tools, which needs only workflows.read.
  integrations: [
    ['viewer', 'credentials.read'],
    ['admin', 'credentials.write'],
    ['viewer', 'mcp.connections.read'],
    ['viewer', 'external-runtimes.read'],
    ['viewer', 'workflows.read'],
  ],
  access: [['viewer', 'members.read'], ['admin', 'org.config.write']],
  agents: [['viewer', 'agents.read'], ['admin', 'org.config.write']],
  ai: [['viewer', 'recovery.read'], ['admin', 'org.config.write']],
  usage: [['viewer', 'dlq.read']],
  infrastructure: [['viewer', 'recovery.read']],
}

export function canOpenSettingsSection(section: OpsSection, access: SettingsAccess | null | undefined): boolean {
  return SETTINGS_SECTION_GATES[section].some(([role, permission]) => canUseGate(access, role, permission))
}

/** The sections the viewer may open, in bar order. */
export function listOpenSettingsSections(access: SettingsAccess | null | undefined): OpsSection[] {
  return OPERATIONS_SUB_SECTIONS.filter((section) => canOpenSettingsSection(section, access))
}

/** The first section the viewer may open; null when none. */
export function firstOpenSettingsSection(access: SettingsAccess | null | undefined): OpsSection | null {
  return listOpenSettingsSections(access)[0] ?? null
}

/** The cluster and dead-letter recovery flow: AI patch, resolve, replay and redrive, all editor routes. */
export function canRecoverFailures(access: SettingsAccess | null | undefined): boolean {
  return ['ai.write', 'recovery.write', 'workflows.write', 'dlq.replay', 'runs.start']
    .every((permission) => canUseGate(access, 'editor', permission))
}
