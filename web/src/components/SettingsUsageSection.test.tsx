import { act, render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { changeAppLanguage } from '../i18n'
import { SettingsUsageSection } from './SettingsUsageSection'

describe('SettingsUsageSection', () => {
  it('shows the long-context pricing tier for claude-haiku-5-5 only', async () => {
    try {
      await act(async () => {
        await changeAppLanguage('en')
      })
      render(
        <SettingsUsageSection
          windowDays={30}
          cost={{
            cache: { inputTokens: 155_000, readSharePercent: 25, readTokens: 20_000, creationTokens: 10_000 },
            providers: [
              {
                provider: 'anthropic',
                model: 'claude-haiku-5-5',
                usd: 0.095,
                tokens: 154_000,
                inputTokens: 150_000,
                cachedInputTokens: 20_000,
                cacheCreationInputTokens: 10_000,
                calls: 2,
                longContext: { thresholdTokens: 100_000, inputUsdPer1M: 0.1, outputUsdPer1M: 0.5, longInputUsdPer1M: 0.5, longOutputUsdPer1M: 2.5 },
              },
              {
                provider: 'anthropic',
                model: 'claude-sonnet-5',
                usd: 0.032,
                tokens: 6_000,
                inputTokens: 5_000,
                cachedInputTokens: 0,
                cacheCreationInputTokens: 0,
                calls: 1,
              },
              {
                provider: 'other',
                model: '',
                aggregated: true,
                usd: 0.001,
                tokens: 100,
                inputTokens: 80,
                cachedInputTokens: 0,
                cacheCreationInputTokens: 0,
                calls: 1,
              },
            ],
          }}
        />,
      )

      const tiers = screen.getAllByTestId('model-long-context-tier')
      expect(tiers).toHaveLength(1)
      expect(tiers[0]).toHaveTextContent('>100K prompt: $0.50 / $2.50 per 1M')

      await act(async () => {
        await changeAppLanguage('es')
      })
      expect(screen.getByTestId('model-long-context-tier')).toHaveTextContent('Prompt >100K: $0.50 / $2.50 por 1M')
    } finally {
      await act(async () => {
        await changeAppLanguage('en')
      })
    }
  })
})
