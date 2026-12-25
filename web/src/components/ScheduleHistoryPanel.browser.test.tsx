import { render, screen } from '@testing-library/react'
import { expect, it, vi } from 'vitest'

import wire from '../../../internal/httpapi/testdata/console-wire.json'
import { api } from '../api'
import { initI18n } from '../i18n'
import '../index.css'
import '../styles/workflow.css'
import { ScheduleHistoryPanel } from './ScheduleHistoryPanel'

vi.mock('../api', () => ({ api: vi.fn() }))

it('fits all 24 hours in the workflow sidebar and colors its legend', async () => {
  initI18n('en')
  vi.mocked(api).mockResolvedValue(wire.populated.schedule)
  const { container } = render(
    <div className="authoring-workflow-tools" style={{ width: 395 }}><ScheduleHistoryPanel workflowId="wf" /></div>,
  )
  await screen.findByText('Next fires')
  for (const selector of ['.authoring-workflow-tools', '.we-schedule-heatmap-scroll', '.we-schedule-legend']) {
    const box = container.querySelector(selector)!
    expect(box.scrollWidth, selector).toBeLessThanOrEqual(box.clientWidth)
  }
  const colors = Array.from(container.querySelectorAll('.we-schedule-legend__swatch'), (node) => getComputedStyle(node).backgroundColor)
  expect(new Set(colors).size).toBe(7)
  expect(colors).not.toContain('rgba(0, 0, 0, 0)')
})
