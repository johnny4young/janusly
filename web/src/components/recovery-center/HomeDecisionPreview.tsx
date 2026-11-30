import { useMemo } from 'react'
import { ArrowRight } from 'lucide-react'
import { useNow } from '../../hooks/useNow'
import { getResolvedLocale, useT } from '../../i18n'
import { actorFromView } from '../../lib/actors'
import type { NeedsYouItem } from '../../lib/api-types.generated'
import { ActorGlyph } from '../ui/ActorGlyph'
import { Button } from '../ui/Button'
import { DeadlineRing, deadlineLeftLabel } from '../ui/DeadlineRing'
import { contextName, decisionTarget, kindLabel } from './decision-inbox-model'
import { RequesterAsk } from './HomeDecisionInbox'
import './home-decision-inbox.css'

/** The selected decision beside the list: what is asked, by whom, until when, and where to decide it. */
export function HomeDecisionPreview({
  item,
  userId,
  onOpen,
}: {
  item: NeedsYouItem
  userId: string | null
  onOpen: (item: NeedsYouItem) => void
}) {
  const { t } = useT()
  const now = useNow()
  const requester = actorFromView(item.requester, userId, t)
  const target = decisionTarget(item)
  const left = deadlineLeftLabel(item.expiresAt, now, t)
  const locale = getResolvedLocale()
  const until = useMemo(() => item.expiresAt
    ? new Intl.DateTimeFormat(locale, { hour: '2-digit', minute: '2-digit' }).format(new Date(item.expiresAt))
    : null, [item.expiresAt, locale])
  return (
    <section className="we-card we-home-preview" aria-labelledby="we-home-preview-title" data-testid="home-decision-preview">
      <header className="we-home-preview__head">
        <div>
          <p className="we-home-preview__kind">
            {t(`home.inbox.kind.${kindLabel(item)}`)}
            {contextName(item) && <> · {contextName(item)}</>}
          </p>
          <h2 id="we-home-preview-title">{item.title}</h2>
        </div>
        {item.expiresAt && (
          <div className="we-home-preview__deadline">
            <DeadlineRing deadlineAt={item.expiresAt} startedAt={item.since} now={now} size={64} testId="home-preview-deadline" />
            {left && (
              <p>
                <strong>{left}</strong>
                {until && <span>{t('home.preview.until', { time: until })}</span>}
              </p>
            )}
          </div>
        )}
      </header>
      <p className="we-home-preview__ask">
        <ActorGlyph actor={requester} size="md" />
        <span><RequesterAsk item={item} userId={userId} /></span>
      </p>
      {target && (
        <footer className="we-home-preview__actions">
          <Button
            type="button"
            variant="primary"
            onClick={() => onOpen(item)}
            trailingIcon={<ArrowRight size={15} />}
            data-testid="home-preview-open"
          >
            {t(`home.preview.open.${target.kind}`)}
          </Button>
        </footer>
      )}
    </section>
  )
}
