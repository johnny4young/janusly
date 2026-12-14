import { describe, expect, it } from 'vitest'
import en from '../i18n/locales/en/common.json'
import es from '../i18n/locales/es/common.json'
import { describeAiError, describeStopReasonAiError } from './ai-error'

const makeT = (dict: Record<string, string>) => (key: string) => dict[key] ?? key

describe('describeAiError', () => {
  it('classifies refusal and truncated stop reasons in EN and ES', () => {
    const tEn = makeT(en)
    const tEs = makeT(es)

    expect(describeAiError(tEn, 'refusal: provider refused the request (category: cyber)'))
      .toBe('The provider refused the request.')
    expect(describeAiError(tEs, 'refusal: provider refused the request'))
      .toBe('El proveedor rechazó la solicitud.')

    expect(describeAiError(tEn, 'truncated: provider response reached the 4096-token output limit; raise ai.maxOutputUnits if needed'))
      .toContain('ai.maxOutputUnits')
    expect(describeAiError(tEs, 'truncated: provider response was truncated at the 2048-token output limit; raise ai.maxOutputUnits if needed'))
      .toContain('ai.maxOutputUnits')
  })

  it.each([
    ['en', en],
    ['es', es],
  ] as const)('suggests the output setting only when it was the limit (%s)', (_, dict) => {
    const t = makeT(dict)
    const fixedCap = 'truncated: provider response was truncated at the 2048-token output limit'
    const contextWindow = "truncated: the request filled the model's context window; shorten the input or use a model with a larger one"
    expect(describeAiError(t, fixedCap)).toBe(dict['aiStudio.aiError.truncatedFixed'])
    expect(describeAiError(t, contextWindow)).toBe(dict['aiStudio.aiError.contextWindow'])
    expect(describeStopReasonAiError(t, contextWindow)).toBe(dict['aiStudio.aiError.contextWindow'])
  })

  it('keeps the provider text when a valid key lacks permission', () => {
    const forbidden = 'auth: POST "https://api.anthropic.com/v1/messages": 403 Forbidden {"type":"permission_error"}'
    expect(describeAiError(makeT(en), forbidden)).toBe(forbidden)
  })

  it('returns null from describeStopReasonAiError for non-stop-reason messages', () => {
    const tEn = makeT(en)
    expect(describeStopReasonAiError(tEn, 'rate limit')).toBeNull()
    expect(describeStopReasonAiError(tEn, 'no_llm_configured')).toBeNull()
  })

  it('preserves quota, rate limit, auth, and passthrough messages', () => {
    const tEn = makeT(en)
    expect(describeAiError(tEn, 'insufficient_quota')).toBe(en['aiStudio.aiError.quota'])
    expect(describeAiError(tEn, 'rate_limit: slow down')).toBe(en['aiStudio.aiError.rate'])
    expect(describeAiError(tEn, 'auth: bad key')).toBe(en['aiStudio.aiError.auth'])
    expect(describeAiError(tEn, 'no_llm_configured')).toBe('no_llm_configured')
  })
})
