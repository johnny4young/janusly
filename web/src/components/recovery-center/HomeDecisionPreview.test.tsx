import { fireEvent, render, screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { inboxItems } from '../../test/needs-you-fixture'
import { decisionTarget } from './decision-inbox-model'
import { HomeDecisionPreview } from './HomeDecisionPreview'

describe('<HomeDecisionPreview />', () => {
  it('names the kind, the deadline and who asks, with one way to decide it', () => {
    const refund = inboxItems()[1]!
    const onOpen = vi.fn()
    render(<HomeDecisionPreview item={refund} userId="viewer" onOpen={onOpen} />)
    const preview = screen.getByTestId('home-decision-preview')
    expect(preview).toHaveTextContent('approval · Customer refunds')
    expect(screen.getByRole('heading', { name: 'Refund $49.00' })).toBeInTheDocument()
    expect(preview).toHaveTextContent('18 minutes left')
    expect(preview).toHaveTextContent(/until /)
    expect(preview).toHaveTextContent('triage-agent asks to run a write')
    fireEvent.click(screen.getByRole('button', { name: 'Open the run' }))
    expect(onOpen).toHaveBeenCalledWith(refund)
  })

  it('sends each kind to where it is decided and offers no button for a handoff yet', () => {
    expect(inboxItems().map(decisionTarget)).toEqual([
      { kind: 'run', runId: 'run-2' }, { kind: 'run', runId: 'run-1' }, null,
      { kind: 'recovery', caseId: 'case-1' }, { kind: 'draft' }, { kind: 'run', runId: 'run-5' },
    ])
    render(<HomeDecisionPreview item={inboxItems()[2]!} userId="viewer" onOpen={vi.fn()} />)
    expect(screen.queryByTestId('home-preview-open')).toBeNull()
    expect(screen.queryByTestId('home-preview-deadline')).toBeNull()
  })
})
