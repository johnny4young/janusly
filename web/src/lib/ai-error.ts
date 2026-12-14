type Translate = (key: string, options?: Record<string, unknown>) => string

export type AiErrorKind = 'refusal' | 'contextWindow' | 'truncated' | 'truncatedFixed' | 'quota' | 'rate' | 'auth'

export function classifyAiError(message: string): AiErrorKind | null {
  const trimmed = message.trim()
  if (/(?:^|:\s*)refusal(?::|\b)|\bprovider\s+refused\b/i.test(trimmed)) return 'refusal'
  if (/\bcontext window\b|\bmodel_context_window_exceeded\b/i.test(trimmed)) return 'contextWindow'
  if (/(?:^|:\s*)truncated(?::|\b)|stop_reason["'\s:=]+max_tokens|\boutput\s+(?:token\s+)?limit\b/i.test(trimmed)) return /ai\.maxOutputUnits/.test(trimmed) ? 'truncated' : 'truncatedFixed'
  if (/quota|billing|insufficient_quota/i.test(trimmed)) return 'quota'
  if (/\brate[_\s-]?limit/i.test(trimmed)) return 'rate'
  // A 403 is a valid key without access; the provider's own text says to what.
  if (/\b403\b|permission_error/i.test(trimmed)) return null
  if (/(?:^|:\s*)auth(?::|\b)|invalid api key|incorrect api key|unauthorized/i.test(trimmed)) return 'auth'
  return null
}

const STOP_REASON_KINDS: ReadonlySet<AiErrorKind> = new Set(['refusal', 'contextWindow', 'truncated', 'truncatedFixed'])

const AI_STUDIO_ERROR_KEYS: Record<AiErrorKind, string> = {
  refusal: 'aiStudio.aiError.refusal',
  contextWindow: 'aiStudio.aiError.contextWindow',
  truncated: 'aiStudio.aiError.truncated',
  truncatedFixed: 'aiStudio.aiError.truncatedFixed',
  quota: 'aiStudio.aiError.quota',
  rate: 'aiStudio.aiError.rate',
  auth: 'aiStudio.aiError.auth',
}

export function describeStopReasonAiError(t: Translate, message: string): string | null {
  const kind = classifyAiError(message)
  return kind && STOP_REASON_KINDS.has(kind) ? t(AI_STUDIO_ERROR_KEYS[kind]) : null
}

export function describeAiError(t: Translate, message: string): string {
  const kind = classifyAiError(message)
  return kind ? t(AI_STUDIO_ERROR_KEYS[kind]) : message
}
