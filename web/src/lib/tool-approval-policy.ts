import { api } from '../api'
import { orgConfigValue } from './org-config-model'
import { invalidateTags } from './query-cache'

const POLICY_KEY = 'tools.approvalRequired'

/** The tools whose every call waits for a person, as the organization's config lists them. */
export async function readToolApprovalList(): Promise<string[]> {
  // Resolve through a promise so a caller that stubs api() still settles.
  const value = orgConfigValue(await Promise.resolve(api('/org/config')), POLICY_KEY)
  return typeof value === 'string' ? value.split(',').map(name => name.trim()).filter(Boolean) : []
}

/** Adds or removes one tool from the organization's always-ask-a-person list and returns
 *  the list the server now holds, or null when the response does not carry one. The
 *  server changes one tool at a time, so another admin's edit is never overwritten. */
export async function setToolApprovalRequired(tool: string, required: boolean): Promise<string[] | null> {
  const result = await api('/org/tool-approval-policy', { method: 'POST', body: JSON.stringify({ tool, required }) })
  const tools = (result as { tools?: unknown } | undefined)?.tools
  invalidateTags(['org-config'])
  return Array.isArray(tools) ? tools.filter((name): name is string => typeof name === 'string') : null
}
