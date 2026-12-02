import type { JsonObject } from '../types'

/** What a step does, read from its type and config: the kicker above its title. */
export type StepClass = 'trigger' | 'reads' | 'writes' | 'tool' | 'agent' | 'agentWrites' | 'person' | 'branch' | 'onError' | 'other'

/** What the canvas knows about the workspace's tools. */
export type StepCatalog = {
  /** Built-in tool name → whether some call can write; null while the catalog is unknown. */
  writeSide: ReadonlyMap<string, boolean> | null
  /** Tools the organization's policy makes wait for a person before every call. */
  approvalRequired: ReadonlySet<string>
}

export type StepAnatomy = {
  kind: StepClass
  /** The approval window in milliseconds, for a person step that has one. */
  windowMs: number | null
  /** The exact call in mono: tool id, condition, cron, assignee. */
  call: string | null
  /** The org's policy makes this step's write wait for a person. */
  needsApproval: boolean
}

const TRIGGERS = new Set(['schedule', 'webhook_received', 'email_received', 'file_dropped', 'mcp_server_event', 'pagerduty_incident'])
const BRANCHES = new Set(['condition', 'router', 'router_llm'])
const PEOPLE = new Set(['approval', 'human_form'])
const READ_METHODS = new Set(['GET', 'HEAD', 'OPTIONS'])

const text = (value: unknown) => typeof value === 'string' && value.trim() ? value.trim() : null
const count = (value: unknown) => Array.isArray(value) ? value.length : value && typeof value === 'object' ? Object.keys(value).length : 0
const positive = (value: unknown) => typeof value === 'number' && Number.isSafeInteger(value) && value > 0 ? value : null

function urlCall(config: JsonObject): string | null {
  const url = text(config.url)
  if (!url) return null
  const method = text(config.method)?.toUpperCase()
  return method ? `${method} ${url}` : url
}

function steps(config: JsonObject, fallback: number) {
  return `maxSteps ${positive(config.maxSteps) ?? fallback}`
}

function callOf(type: string, config: JsonObject): string | null {
  switch (type) {
    case 'tool': return text(config.tool)
    case 'http': return urlCall(config)
    case 'mcp_tool': {
      const alias = text(config.connectionAlias)
      const tool = text(config.toolName)
      return alias && tool ? `${alias} · ${tool}` : null
    }
    case 'agent': {
      const tool = text(config.tool)
      return tool ? `${tool} · ${steps(config, 3)}` : steps(config, 3)
    }
    case 'multi_agent': return `${count(config.agents)} agents · ${steps(config, 2)}`
    case 'condition': return text(config.expression)
    case 'approval': {
      const assignee = text(config.assignee)
      return assignee ? `assignee: ${assignee}` : null
    }
    case 'schedule': return text(config.cronExpression)
    case 'webhook_received': {
      const provider = text(config.provider)
      if (provider) return [provider, text(config.webhookCredential)].filter(Boolean).join(' · ')
      return text(config.endpointKey)
    }
    case 'email_received': return text(config.aliasKey)
    case 'file_dropped': {
      const bucket = text(config.bucket)
      return bucket ? [bucket, text(config.prefix)].filter(Boolean).join('/') : null
    }
    case 'mcp_server_event': {
      const alias = text(config.connectionAlias)
      const resource = text(config.resourceUri)
      return alias && resource ? `${alias} · ${resource}` : null
    }
    case 'pagerduty_incident': return text(config.webhookCredential)
    case 'subworkflow': {
      const id = text(config.workflowId)
      const version = positive(config.version)
      return id && version ? `${id}@v${version}` : id
    }
    case 'wait_until': return text(config.duration) ?? text(config.until)
    case 'loop': return config.mode === 'for_each' ? text(config.tool) : text(config.items)
    case 'transform': {
      const mapping = config.mapping
      return mapping && typeof mapping === 'object' && !Array.isArray(mapping) && count(mapping) > 0
        ? `{ ${Object.keys(mapping).join(', ')} }`
        : null
    }
    case 'router':
    case 'router_llm': return count(config.candidates) > 0 ? `${count(config.candidates)} candidates` : null
    case 'parallel_fork': return count(config.branches) > 0 ? `${count(config.branches)} branches` : null
    case 'join': return count(config.sources) > 0 ? `${count(config.sources)} sources` : null
    default: return null
  }
}

/** A tool call's class: writes, reads, or unknown until the catalog loads. */
function toolClass(tool: string | null, catalog: StepCatalog): StepClass {
  const writes = tool ? catalog.writeSide?.get(tool) : undefined
  if (writes === undefined) return 'tool'
  return writes ? 'writes' : 'reads'
}

function classOf(type: string, config: JsonObject, tool: string | null, catalog: StepCatalog): StepClass {
  if (TRIGGERS.has(type)) return 'trigger'
  if (BRANCHES.has(type)) return 'branch'
  if (PEOPLE.has(type)) return 'person'
  if (type === 'agent' || type === 'multi_agent') return config.allowWriteTools === true ? 'agentWrites' : 'agent'
  // Readiness treats every MCP tool call as a write.
  if (type === 'mcp_tool') return 'writes'
  if (type === 'http') return READ_METHODS.has((text(config.method) ?? 'GET').toUpperCase()) ? 'reads' : 'writes'
  if (type === 'tool') return toolClass(tool, catalog)
  return 'other'
}

/**
 * Reads one step for the canvas. A step reached only through on-error paths
 * is named for that role first; its call keeps saying what it does.
 */
export function readStepAnatomy(type: string, config: JsonObject, catalog: StepCatalog, onErrorOnly = false): StepAnatomy {
  const tool = type === 'tool' ? text(config.tool) : null
  // The policy names built-in tools: a tool or agent step's own, and http.request for an HTTP step.
  const listed = type === 'http' ? 'http.request' : type === 'tool' || type === 'agent' || type === 'multi_agent' ? text(config.tool) : null
  return {
    kind: onErrorOnly ? 'onError' : classOf(type, config, tool, catalog),
    windowMs: type === 'approval' ? positive(config.decisionTimeoutMs) : null,
    call: callOf(type, config),
    needsApproval: listed !== null && catalog.approvalRequired.has(listed),
  }
}
