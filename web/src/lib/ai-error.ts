type Translate = (key: string, options?: Record<string, unknown>) => string

export type AiErrorKind = 'refusal' | 'truncated' | 'quota' | 'rate' | 'auth'

export function classifyAiError(message: string): AiErrorKind | null {
  const trimmed = message.trim()
  if (/(?:^|:\s*)refusal(?::|\b)|\bprovider\s+refused\b/i.test(trimmed)) return 'refusal'
  if (/(?:^|:\s*)truncated(?::|\b)|stop_reason["'\s:=]+max_tokens|\boutput\s+(?:token\s+)?limit\b|\bmodel_context_window_exceeded\b/i.test(trimmed)) return 'truncated'
  if (/quota|billing|insufficient_quota/i.test(trimmed)) return 'quota'
  if (/\brate[_\s-]?limit/i.test(trimmed)) return 'rate'
  if (/(?:^|:\s*)auth(?::|\b)|invalid api key|incorrect api key|unauthorized/i.test(trimmed)) return 'auth'
  return null
}

export function describeStopReasonAiError(t: Translate, message: string): string | null {
  const kind = classifyAiError(message)
  if (kind === 'refusal') return t('aiStudio.aiError.refusal')
  if (kind === 'truncated') return t('aiStudio.aiError.truncated')
  return null
}

const AI_STUDIO_ERROR_KEYS: Record<AiErrorKind, string> = {
  refusal: 'aiStudio.aiError.refusal',
  truncated: 'aiStudio.aiError.truncated',
  quota: 'aiStudio.aiError.quota',
  rate: 'aiStudio.aiError.rate',
  auth: 'aiStudio.aiError.auth',
}

export function describeAiError(t: Translate, message: string): string {
  const kind = classifyAiError(message)
  return kind ? t(AI_STUDIO_ERROR_KEYS[kind]) : message
}
