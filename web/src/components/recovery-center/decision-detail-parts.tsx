import { useState, type ReactNode } from 'react'

import { NEEDS_YOU_TAGS } from '../../hooks/useNeedsYou'
import { getResolvedLocale, tApiError, useT } from '../../i18n'
import type { NeedsYouItem } from '../../lib/api-types.generated'
import { useWorkflowStore } from '../../store'
import { Button } from '../ui/Button'

/** A decision changes what the inbox reads, so deciding refreshes the same tags. */
export const DECIDED_TAGS = NEEDS_YOU_TAGS

const clockFormats = new Map<string, Intl.DateTimeFormat>()

/** A time as HH:MM, with the date when asked; one formatter per locale and shape. */
export function clockTime(at: string, withDate = false): string {
  const locale = getResolvedLocale()
  const key = `${locale}:${withDate}`
  let format = clockFormats.get(key)
  if (!format) {
    format = new Intl.DateTimeFormat(locale, withDate
      ? { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' }
      : { hour: '2-digit', minute: '2-digit' })
    clockFormats.set(key, format)
  }
  return format.format(new Date(at))
}

export type ActionSpec = { label: string; onClick: () => void; busy?: boolean; disabled?: boolean; testId: string }

/** One primary answer, an optional deny and a way to where the decision lives, each with its key. */
export function DecisionActions({ approve, deny, open, note }: { approve?: ActionSpec; deny?: ActionSpec; open?: ActionSpec; note?: ReactNode }) {
  const { t } = useT()
  const key = (letter: 'a' | 'd' | 'o') => ({
    'aria-keyshortcuts': letter,
    trailingIcon: <kbd className="we-home-detail__key" aria-hidden="true">{letter.toUpperCase()}</kbd>,
  })
  return (
    <footer className="we-home-detail__actions">
      {approve && (
        <Button
          type="button"
          variant="primary"
          size="lg"
          className="we-home-detail__approve"
          onClick={approve.onClick}
          loading={approve.busy}
          loadingLabel={t('common.working')}
          disabled={approve.disabled}
          data-testid={approve.testId}
          {...key('a')}
        >
          {approve.label}
        </Button>
      )}
      {deny && (
        <Button
          type="button"
          variant="danger-outline"
          size="lg"
          onClick={deny.onClick}
          loading={deny.busy}
          loadingLabel={t('common.working')}
          disabled={deny.disabled}
          data-testid={deny.testId}
          {...key('d')}
        >
          {deny.label}
        </Button>
      )}
      {open && (
        <Button
          type="button"
          variant={approve ? 'ghost' : 'primary'}
          size={approve ? 'md' : 'lg'}
          className={approve ? 'we-home-detail__open' : 'we-home-detail__approve'}
          onClick={open.onClick}
          data-testid={open.testId}
          {...key('o')}
        >
          {open.label}
        </Button>
      )}
      {note && <p className="we-home-detail__note">{note}</p>}
    </footer>
  )
}

/** Runs one decision request: a toast and fresh reads on success, the server's reason on refusal. */
export function useDecide(item: NeedsYouItem) {
  const { t } = useT()
  const addToast = useWorkflowStore((state) => state.addToast)
  const bumpPlatformVersion = useWorkflowStore((state) => state.bumpPlatformVersion)
  const [busy, setBusy] = useState<'approve' | 'deny' | null>(null)
  const [error, setError] = useState<string | null>(null)
  // Stays locked after a success until the inbox drops the item or a re-read shows who decided.
  const [decided, setDecided] = useState(false)
  const decide = async (choice: 'approve' | 'deny', request: () => Promise<unknown>, failure: string): Promise<boolean> => {
    setBusy(choice)
    setError(null)
    try {
      await request()
      addToast(t(choice === 'approve' ? 'home.detail.toast.approved' : 'home.detail.toast.denied', { title: item.title }), 'success')
      setDecided(true)
      bumpPlatformVersion(DECIDED_TAGS)
      return true
    } catch (caught) {
      setError(tApiError(caught) || failure)
      return false
    } finally {
      setBusy(null)
    }
  }
  /** Approve or Deny, labelled and locked while either is in flight or once one succeeded. */
  const action = (choice: 'approve' | 'deny', onClick: () => void): ActionSpec => ({
    label: t(choice === 'approve' ? 'home.detail.approve' : 'home.detail.deny'),
    onClick, busy: busy === choice, disabled: busy !== null || decided, testId: `home-detail-${choice}`,
  })
  return { busy, error, decide, action }
}

export function DecisionError({ error }: { error: string | null }) {
  return error ? <p className="we-home-detail__error" role="alert" data-testid="home-detail-error">{error}</p> : null
}
