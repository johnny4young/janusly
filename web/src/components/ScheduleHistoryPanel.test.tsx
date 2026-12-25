import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { cleanup, render, waitFor } from '@testing-library/react'

vi.mock('../api', () => ({
  api: vi.fn(),
}))

// Store mock: the panel reads currentWorkflowId / currentWorkflowSaved /
// platformVersion. A saved workflow with id `wf-1` is the default.
const storeState = {
  currentWorkflowId: 'wf-1',
  currentWorkflowSaved: true,
}

vi.mock('../store', () => ({
  useWorkflowStore: vi.fn((selector?: (s: typeof storeState) => unknown) => {
    if (typeof selector === 'function') return selector(storeState)
    return storeState
  }),
}))

import { api } from '../api'
import { changeAppLanguage } from '../i18n'
import wire from '../../../internal/httpapi/testdata/console-wire.json'
import { ScheduleHistoryPanel } from './ScheduleHistoryPanel'

const apiMock = vi.mocked(api)

const EMPTY_RESPONSE = wire.empty.schedule
const POPULATED_RESPONSE = wire.populated.schedule

beforeEach(() => {
  vi.clearAllMocks()
  storeState.currentWorkflowId = 'wf-1'
  storeState.currentWorkflowSaved = true
  changeAppLanguage('en')
})

afterEach(() => {
  cleanup()
  changeAppLanguage('en')
})

describe('ScheduleHistoryPanel', () => {
  it('renders null when there is no saved workflow', () => {
    storeState.currentWorkflowSaved = false
    const { container } = render(<ScheduleHistoryPanel />)
    expect(container.firstChild).toBeNull()
    expect(apiMock).not.toHaveBeenCalled()
  })

  it('renders the empty-history state when no fires are recorded', async () => {
    apiMock.mockResolvedValueOnce(EMPTY_RESPONSE)
    const { container } = render(<ScheduleHistoryPanel />)
    await waitFor(() => {
      expect(container.textContent).toContain('No scheduled fires recorded yet')
    })
    // The SVG grid still renders (7 days × 24 hours = 168 cell rects).
    const gridCells = container.querySelectorAll('.we-schedule-heatmap rect.we-schedule-heatmap__cell')
    expect(gridCells.length).toBe(168)
    // Every grid cell is empty in the no-fire state.
    const filled = container.querySelectorAll(
      '.we-schedule-heatmap rect.we-schedule-heatmap__cell:not(.we-schedule-heatmap__cell--empty)',
    )
    expect(filled.length).toBe(0)
  })

  it('renders the heatmap, success/fail rollups, and next-fire previews when populated', async () => {
    apiMock.mockResolvedValueOnce(POPULATED_RESPONSE)
    const { container } = render(<ScheduleHistoryPanel />)
    await waitFor(() => {
      expect(container.querySelector('.we-schedule-heatmap')).not.toBeNull()
    })
    // Rollups.
    expect(container.textContent).toContain('7 succeeded')
    expect(container.textContent).toContain('4 failed')
    expect(container.textContent).toContain('Times in UTC')
    // Mon all succeeded, Tue mixed, Wed all failed, Thu timed out and running,
    // Fri succeeded and running, Sat only waiting.
    const filled = Array.from(container.querySelectorAll(
      '.we-schedule-heatmap rect.we-schedule-heatmap__cell:not(.we-schedule-heatmap__cell--empty)',
    ))
    expect(filled.map((cell) => cell.classList[1]?.replace('we-schedule-heatmap__cell--', ''))).toEqual([
      'success-3', 'mixed-3', 'fail-3', 'mixed-2', 'success-2', 'active',
    ])
    // Per-cell tooltip carries the success/fail split.
    expect(filled[0]?.querySelector('title')?.textContent).toContain('4 fires (4 ok, 0 failed, 0 in progress)')
    expect(filled[3]?.querySelector('title')?.textContent).toContain('2 fires (0 ok, 0 failed, 1 in progress)')
    // Every tone in the grid is named in the legend.
    for (const label of ['Not all succeeded', 'Half or more failed', 'In progress']) expect(container.textContent).toContain(label)
    // Next-fires preview: the active entry lists its fires, the disabled one has none.
    expect(container.textContent).toContain('0 9 * * *')
    expect(container.textContent).toContain('0 12 * * 1')
    expect(container.textContent).toContain('Active')
    expect(container.textContent).toContain('Disabled')
    expect(container.textContent).toContain('No upcoming fires for this cron')
    const fireItems = container.querySelectorAll('.we-schedule-entry__fires li')
    expect(fireItems.length).toBe(5)
  })

  it.each([
    { succeeded: 12, failed: 0, inProgress: 1, tone: 'success' },
    { succeeded: 3, failed: 2, inProgress: 0, tone: 'mixed' },
    { succeeded: 1, failed: 1, inProgress: 4, tone: 'fail' },
    // The rest were cancelled.
    { succeeded: 0, failed: 1, inProgress: 0, total: 6, tone: 'mixed' },
  ])('rates finished fires only: $succeeded ok, $failed failed, $inProgress running is $tone', async ({ tone, ...counts }) => {
    const total = counts.total ?? counts.succeeded + counts.failed + counts.inProgress
    apiMock.mockResolvedValueOnce({
      ...POPULATED_RESPONSE, cells: [{ dayOfWeek: 1, hour: 9, anomaly: false, ...counts, total }],
    })
    const { container } = render(<ScheduleHistoryPanel />)
    await waitFor(() => {
      expect(container.querySelector(`rect.we-schedule-heatmap__cell--${tone}-3`)).not.toBeNull()
    })
  })

  it.each([
    ['en', 'Paused', 'No fires until the workflow resumes'],
    ['es', 'En pausa', 'Sin disparos hasta que se reanude el workflow'],
  ] as const)('promises no fires while the workflow is paused (%s)', async (language, pill, note) => {
    changeAppLanguage(language)
    apiMock.mockResolvedValueOnce({ ...POPULATED_RESPONSE, workflowStatus: 'paused_upstream_degraded' })
    const { container } = render(<ScheduleHistoryPanel />)
    await waitFor(() => expect(container.textContent).toContain(note))
    expect(Array.from(container.querySelectorAll('.we-schedule-entry .we-pill'), (node) => node.textContent)[0]).toBe(pill)
    expect(container.querySelectorAll('.we-schedule-entry__fires li').length).toBe(0)
  })

  it('shows the next fires in the zone the panel names', async () => {
    apiMock.mockResolvedValueOnce({ ...POPULATED_RESPONSE, timezone: 'Asia/Tokyo' })
    const { container } = render(<ScheduleHistoryPanel />)
    await waitFor(() => expect(container.textContent).toContain('Times in Asia/Tokyo'))
    // 09:00Z on August 4.
    expect(container.querySelector('.we-schedule-entry__fires li')?.textContent).toMatch(/^8\/4\/2026, 6:00:00\sPM$/)
  })

  it.each([
    ['en', 'Showing the most recent 5000 fires'],
    ['es', 'Mostrando los 5000 disparos más recientes'],
  ] as const)('says when older fires were left out (%s)', async (language, note) => {
    changeAppLanguage(language)
    apiMock.mockResolvedValueOnce({ ...POPULATED_RESPONSE, capped: true })
    const { container } = render(<ScheduleHistoryPanel />)
    await waitFor(() => expect(container.textContent).toContain(note))
  })

  it('renders the error state when the fetch rejects', async () => {
    apiMock.mockRejectedValueOnce(new Error('boom'))
    const { container } = render(<ScheduleHistoryPanel />)
    await waitFor(() => {
      expect(container.querySelector('[role="alert"]')).not.toBeNull()
    })
    expect(container.textContent).toContain('Could not load schedule history')
  })

  it('renders Spanish copy when the locale is es', async () => {
    changeAppLanguage('es')
    apiMock.mockResolvedValueOnce(EMPTY_RESPONSE)
    const { container } = render(<ScheduleHistoryPanel />)
    await waitFor(() => {
      expect(container.textContent).toContain('Aún no hay disparos programados registrados')
    })
    // ES title kicker + empty-state copy. "Schedule" stays English (accepted
    // technical noun), but the kicker + body are translated.
    expect(container.textContent).toContain('Observabilidad de cron')
  })
})

describe('ScheduleHistoryPanel — anomaly overlay', () => {
  it('renders a corner dot + tooltip note for an anomalous cell', async () => {
    apiMock.mockResolvedValueOnce(POPULATED_RESPONSE)
    const { container } = render(<ScheduleHistoryPanel />)
    await waitFor(() => {
      expect(container.querySelector('.we-schedule-heatmap')).not.toBeNull()
    })
    // Exactly one in-grid anomaly dot (the flagged cell), not the legend swatch.
    const dots = container.querySelectorAll('.we-schedule-heatmap circle.we-schedule-heatmap__anomaly-dot')
    expect(dots.length).toBe(1)
    // The anomalous cell's tooltip carries the anomaly note.
    const titles = Array.from(
      container.querySelectorAll('.we-schedule-heatmap rect.we-schedule-heatmap__cell title'),
    ).map((node) => node.textContent ?? '')
    expect(titles.some((text) => text.includes('Elevated failure rate vs the schedule baseline'))).toBe(true)
    // Legend exposes the anomaly marker + label.
    expect(container.querySelector('.we-schedule-legend__anomaly-dot')).not.toBeNull()
    expect(container.textContent).toContain('Anomaly')
  })

  it('renders no in-grid anomaly dot when no cell is flagged', async () => {
    apiMock.mockResolvedValueOnce({
      ...POPULATED_RESPONSE, cells: POPULATED_RESPONSE.cells.filter((cell) => !cell.anomaly),
    })
    const { container } = render(<ScheduleHistoryPanel />)
    await waitFor(() => {
      expect(container.querySelector('.we-schedule-heatmap')).not.toBeNull()
    })
    expect(
      container.querySelectorAll('.we-schedule-heatmap circle.we-schedule-heatmap__anomaly-dot').length,
    ).toBe(0)
  })
})
