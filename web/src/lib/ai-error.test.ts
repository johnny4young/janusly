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
    expect(describeAiError(tEs, 'truncated: provider response reached the 4096-token output limit'))
      .toContain('ai.maxOutputUnits')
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
