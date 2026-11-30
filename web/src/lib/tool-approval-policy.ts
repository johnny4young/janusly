import { api } from '../api'

/** Adds or removes one tool from the organization's always-ask-a-person list and returns
 *  the list the server now holds, or null when the response does not carry one. The
 *  server changes one tool at a time, so another admin's edit is never overwritten. */
export async function setToolApprovalRequired(tool: string, required: boolean): Promise<string[] | null> {
  const result = await api('/org/tool-approval-policy', { method: 'POST', body: JSON.stringify({ tool, required }) })
  const tools = (result as { tools?: unknown } | undefined)?.tools
  return Array.isArray(tools) ? tools.filter((name): name is string => typeof name === 'string') : null
}
