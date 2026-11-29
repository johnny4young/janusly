import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { ActorGlyph } from './ActorGlyph'

describe('<ActorGlyph />', () => {
  it('gives each actor kind its own shape and an accessible name', () => {
    render(
      <>
        <ActorGlyph actor={{ kind: 'person', name: 'Ana Ruiz', monogram: 'AR' }} testId="named" />
        <ActorGlyph actor={{ kind: 'person', name: null, monogram: null }} testId="anyone" />
        <ActorGlyph actor={{ kind: 'agent', name: 'ops-claude', monogram: null }} testId="agent" />
        <ActorGlyph actor={{ kind: 'ai', name: null, monogram: null }} testId="ai" />
        <ActorGlyph actor={{ kind: 'system', name: null, monogram: null }} size="lg" testId="system" />
      </>,
    )
    expect(screen.getByRole('img', { name: 'Ana Ruiz' })).toHaveTextContent('AR')
    expect(screen.getByTestId('anyone')).toHaveAccessibleName('A person')
    expect(screen.getByTestId('anyone').querySelector('[data-face="bust"]')).not.toBeNull()
    expect(screen.getByTestId('agent')).toHaveAccessibleName('Agent ops-claude')
    expect(screen.getByTestId('agent')).toHaveAttribute('data-kind', 'agent')
    expect(screen.getByTestId('ai')).toHaveAccessibleName('Janusly AI')
    expect(screen.getByTestId('system')).toHaveTextContent('SY')
    expect(screen.getByTestId('system')).toHaveAttribute('data-size', 'lg')
  })

  it('shows the name beside the glyph and hides the glyph from assistive tech', () => {
    render(<ActorGlyph actor={{ kind: 'agent', name: 'ops-claude', monogram: null }} withName testId="who" />)
    const who = screen.getByTestId('who')
    expect(who).toHaveTextContent('ops-claude')
    expect(who.querySelector('.ui-actor-glyph')).toHaveAttribute('aria-hidden', 'true')
    expect(who.querySelector('.ui-actor__name')).toHaveAttribute('data-kind', 'agent')
    expect(who.querySelector('.ui-actor__name')).toHaveAttribute('aria-hidden', 'true')
    expect(who.querySelector('.we-sr-only')).toHaveTextContent('Agent ops-claude')
  })
})
