import { describe, expect, it } from 'vitest'

import {
  ALERT_CHANNEL_PARAMS_SCHEMAS,
  ALERT_COOLDOWN_SECONDS_DEFAULT,
  ALERT_COOLDOWN_SECONDS_MAX,
  ALERT_COOLDOWN_SECONDS_MIN,
  ALERT_PARAMS_SCHEMAS,
  ALERT_POLICY_CHANNELS_MAX,
  ALERT_TRIGGERS,
  AlertPolicyConfigSchema,
  validateAlertPolicyConfig,
} from './alert-policy'

const baseChannel = {
  destination: 'slack' as const,
  credentialName: 'Ops Slack',
  params: { channel: '#incidents' },
}

const basePolicy = {
  name: 'DLQ alarm',
  trigger: 'dlq.entry_created' as const,
  parameters: {},
  channels: [baseChannel],
  cooldownSeconds: 600,
  enabled: true,
}

describe('AlertPolicyConfigSchema', () => {
  it('accepts the minimum-viable policy', () => {
    const parsed = AlertPolicyConfigSchema.safeParse(basePolicy)
    expect(parsed.success).toBe(true)
  })

  it('rejects unknown triggers', () => {
    const parsed = AlertPolicyConfigSchema.safeParse({ ...basePolicy, trigger: 'unknown.event' })
    expect(parsed.success).toBe(false)
  })

  it('rejects cooldown below the minimum', () => {
    const parsed = AlertPolicyConfigSchema.safeParse({
      ...basePolicy,
      cooldownSeconds: ALERT_COOLDOWN_SECONDS_MIN - 1,
    })
    expect(parsed.success).toBe(false)
  })

  it('rejects cooldown above the maximum', () => {
    const parsed = AlertPolicyConfigSchema.safeParse({
      ...basePolicy,
      cooldownSeconds: ALERT_COOLDOWN_SECONDS_MAX + 1,
    })
    expect(parsed.success).toBe(false)
  })

  it('rejects more channels than the cap', () => {
    const parsed = AlertPolicyConfigSchema.safeParse({
      ...basePolicy,
      channels: Array.from({ length: ALERT_POLICY_CHANNELS_MAX + 1 }, () => baseChannel),
    })
    expect(parsed.success).toBe(false)
  })

  it('defaults cooldown / enabled / parameters when absent', () => {
    const parsed = AlertPolicyConfigSchema.parse({
      name: 'minimal',
      trigger: 'dlq.entry_created',
      channels: [baseChannel],
    })
    expect(parsed.cooldownSeconds).toBe(ALERT_COOLDOWN_SECONDS_DEFAULT)
    expect(parsed.enabled).toBe(true)
    expect(parsed.parameters).toEqual({})
  })

  it('rejects unknown top-level keys (strict mode)', () => {
    const parsed = AlertPolicyConfigSchema.safeParse({ ...basePolicy, extraField: 'nope' })
    expect(parsed.success).toBe(false)
  })
})

describe('ALERT_PARAMS_SCHEMAS', () => {
  it('has an entry for every trigger', () => {
    for (const trigger of ALERT_TRIGGERS) {
      expect(ALERT_PARAMS_SCHEMAS[trigger]).toBeDefined()
    }
  })

  it('approval.stalled requires stalledMinutes', () => {
    const parsed = ALERT_PARAMS_SCHEMAS['approval.stalled'].safeParse({})
    expect(parsed.success).toBe(false)
  })

  it('dlq.entry_created accepts empty parameters (no filters)', () => {
    const parsed = ALERT_PARAMS_SCHEMAS['dlq.entry_created'].safeParse({})
    expect(parsed.success).toBe(true)
  })

  it('dlq.entry_created rejects errorSignaturePattern over 200 chars', () => {
    const parsed = ALERT_PARAMS_SCHEMAS['dlq.entry_created'].safeParse({
      errorSignaturePattern: 'x'.repeat(201),
    })
    expect(parsed.success).toBe(false)
  })

  it('recovery_item.created accepts an empty filter and severity arrays', () => {
    expect(ALERT_PARAMS_SCHEMAS['recovery_item.created'].safeParse({}).success).toBe(true)
    expect(
      ALERT_PARAMS_SCHEMAS['recovery_item.created'].safeParse({ severities: ['p1', 'p2'] }).success,
    ).toBe(true)
    expect(
      ALERT_PARAMS_SCHEMAS['recovery_item.created'].safeParse({ severities: ['unknown'] }).success,
    ).toBe(false)
  })
})

describe('ALERT_CHANNEL_PARAMS_SCHEMAS', () => {
  it('slack params accept only a UUID interaction connection id', () => {
    expect(ALERT_CHANNEL_PARAMS_SCHEMAS.slack.safeParse({
      interactionConnectionId: 'f36c0018-ae36-4d96-96c2-c7ed81669e9e',
    }).success).toBe(true)
    expect(ALERT_CHANNEL_PARAMS_SCHEMAS.slack.safeParse({
      interactionConnectionId: 'connection-1',
    }).success).toBe(false)
  })

  it('webhook params require url', () => {
    const parsed = ALERT_CHANNEL_PARAMS_SCHEMAS.webhook.safeParse({})
    expect(parsed.success).toBe(false)
  })

  it('webhook accepts a valid url', () => {
    const parsed = ALERT_CHANNEL_PARAMS_SCHEMAS.webhook.safeParse({
      url: 'https://webhook.site/abc',
    })
    expect(parsed.success).toBe(true)
  })
})

describe('validateAlertPolicyConfig', () => {
  it('returns ok for a fully valid policy', () => {
    const result = validateAlertPolicyConfig({
      ...basePolicy,
      channels: [
        {
          destination: 'webhook',
          credentialName: 'self webhook',
          params: { url: 'https://webhook.site/abc' },
        },
      ],
    })
    expect(result.ok).toBe(true)
  })

  it('flags missing required params per trigger', () => {
    const result = validateAlertPolicyConfig({
      ...basePolicy,
      trigger: 'approval.stalled',
      parameters: {},
    })
    expect(result.ok).toBe(false)
    if (!result.ok) {
      expect(result.errors.some((e) => e.field === 'parameters')).toBe(true)
    }
  })

  it('flags missing required channel params with the channel index', () => {
    const result = validateAlertPolicyConfig({
      ...basePolicy,
      channels: [
        {
          destination: 'webhook',
          credentialName: 'self webhook',
          params: {},
        },
      ],
    })
    expect(result.ok).toBe(false)
    if (!result.ok) {
      const channelError = result.errors.find((e) => e.field === 'channels')
      expect(channelError?.channelIndex).toBe(0)
    }
  })

  it('flags errors on the right channel index in a multi-channel policy', () => {
    const result = validateAlertPolicyConfig({
      ...basePolicy,
      channels: [
        baseChannel,
        {
          destination: 'webhook',
          credentialName: 'self webhook',
          params: {},
        },
      ],
    })
    expect(result.ok).toBe(false)
    if (!result.ok) {
      const channelError = result.errors.find((e) => e.field === 'channels')
      expect(channelError?.channelIndex).toBe(1)
    }
  })
})
