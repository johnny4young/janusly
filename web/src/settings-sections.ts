import { OPERATIONS_SUB_SECTIONS, type OpsSection } from './components/operations-section-bus'
import type { SessionOrganization } from './identity-context'

const SETTINGS_SECTION_PERMISSIONS: Record<OpsSection, readonly string[]> = {
  organization: ['org.config.write', 'recovery.read', 'workflows.read'],
  reliability: ['alerts.read', 'upstream.read', 'dlq.read'],
  // Connections also hands off to Tools, which needs only workflows.read.
  integrations: [
    'credentials.read',
    'credentials.write',
    'mcp.connections.read',
    'external-runtimes.read',
    'workflows.read',
  ],
  access: ['members.read', 'org.config.write', 'org.permissions.write'],
  agents: ['agents.read', 'org.config.write'],
  ai: ['recovery.read', 'org.config.write'],
  usage: ['recovery.read'],
  infrastructure: ['recovery.read'],
}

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

export function canOpenSettingsSection(
  section: OpsSection,
  permissions: readonly string[] | undefined,
): boolean {
  if (permissions === undefined) return true
  return SETTINGS_SECTION_PERMISSIONS[section].some((permission) =>
    permissions.includes(permission))
}

/** The sections the viewer may open, in bar order. */
export function listOpenSettingsSections(permissions: readonly string[] | undefined): OpsSection[] {
  return OPERATIONS_SUB_SECTIONS.filter((section) => canOpenSettingsSection(section, permissions))
}

/** The first section the viewer may open; null when none. */
export function firstOpenSettingsSection(permissions: readonly string[] | undefined): OpsSection | null {
  return listOpenSettingsSections(permissions)[0] ?? null
}
