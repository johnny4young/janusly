import { useEffect } from 'react'
import { useT } from '../i18n'
import { isKeyboardShortcutTypingTarget } from '../keyboard-shortcut-target'
import { JANUSLY_AI } from '../lib/actors'
import { proposalChangeCount, toggleProposalPreview, useProposalPreview } from './proposal-preview'
import { ActorGlyph } from './ui/ActorGlyph'
import { Button } from './ui/Button'

/** Says the dashed steps are a proposal, and shows or hides them (G). */
export function ProposalCanvasBanner({ active }: { active: boolean }) {
  const { t } = useT()
  const proposal = useProposalPreview(state => state.proposal)
  const hidden = useProposalPreview(state => state.hidden)
  useEffect(() => {
    if (!active) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key.toLowerCase() !== 'g' || event.metaKey || event.ctrlKey || event.altKey || event.repeat) return
      if (event.defaultPrevented || isKeyboardShortcutTypingTarget(event.target)) return
      event.preventDefault()
      toggleProposalPreview()
    }
    document.addEventListener('keydown', onKeyDown)
    return () => document.removeEventListener('keydown', onKeyDown)
  }, [active])
  if (!proposal) return null
  return (
    <div className="canvas-proposal-banner" data-testid="canvas-proposal-banner">
      <ActorGlyph actor={JANUSLY_AI} size="sm" />
      <strong>{t('canvas.proposal.title', { count: proposalChangeCount(proposal) })}</strong>
      <span>{t(hidden ? 'canvas.proposal.hiddenBody' : 'canvas.proposal.body')}</span>
      <Button
        size="sm"
        aria-keyshortcuts="G"
        data-testid="canvas-proposal-toggle"
        onClick={toggleProposalPreview}
        trailingIcon={<kbd aria-hidden="true">G</kbd>}
      >
        {t(hidden ? 'canvas.proposal.show' : 'canvas.proposal.hide')}
      </Button>
    </div>
  )
}
