import { useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode } from 'react'
import { AlertTriangle, ArrowRight, Check, CheckCircle2, LoaderCircle } from 'lucide-react'
import type { NeedsYouRead } from '../../hooks/useNeedsYou'
import { useNow } from '../../hooks/useNow'
import { useT } from '../../i18n'
import type { Translate } from '../../i18n/resources'
import { actorFromView, actorName } from '../../lib/actors'
import type { NeedsYouItem } from '../../lib/api-types.generated'
import { ActorGlyph } from '../ui/ActorGlyph'
import { Button } from '../ui/Button'
import { DeadlineRing, requestDeadlineState } from '../ui/DeadlineRing'
import { StatusSummary } from '../ui/StatusSummary'
import {
  askKey,
  contextName,
  decisionKey,
  filterCounts,
  firstDecision,
  INBOX_FILTERS,
  kindLabel,
  sectionInbox,
  step,
  type InboxFilter,
} from './decision-inbox-model'
import './home-decision-inbox.css'

const MINUTE_MS = 60_000

/** How long a decision without a deadline has waited, in its largest whole unit. */
function waitedLabel(since: string | null, now: number, t: Translate): string | null {
  const start = since ? Date.parse(since) : Number.NaN
  if (!Number.isFinite(start)) return null
  const minutes = Math.max(1, Math.floor((now - start) / MINUTE_MS))
  if (minutes < 60) return t('home.inbox.waited.minutes', { count: minutes })
  const hours = Math.floor(minutes / 60)
  if (hours < 48) return t('home.inbox.waited.hours', { count: hours })
  return t('home.inbox.waited.days', { count: Math.floor(hours / 24) })
}

/** Who asks and what they ask for; a form names no requester, as it is assigned to the viewer. */
export function RequesterAsk({ item, userId }: { item: NeedsYouItem; userId: string | null }) {
  const { t } = useT()
  const requester = actorFromView(item.requester, userId, t)
  return (
    <>
      {item.kind !== 'human_form' && (
        <span className="we-home-inbox__who" data-kind={requester.kind}>{actorName(requester, t)}</span>
      )}
      {' '}{t(askKey(item))}
    </>
  )
}

function DecisionRow({
  item,
  selected,
  userId,
  now,
  onSelect,
}: {
  item: NeedsYouItem
  selected: boolean
  userId: string | null
  now: number
  onSelect: () => void
}) {
  const { t } = useT()
  const key = decisionKey(item)
  const deadline = item.expiresAt ? requestDeadlineState(item.expiresAt, item.since, now) : null
  const waited = deadline ? null : waitedLabel(item.since, now, t)
  const context = contextName(item)
  return (
    <li>
      <button
        type="button"
        className="we-home-inbox__row"
        data-selected={selected ? 'true' : undefined}
        aria-current={selected ? 'true' : undefined}
        data-decision-key={key}
        onClick={onSelect}
        data-testid={`home-inbox-row-${key}`}
      >
        <ActorGlyph actor={actorFromView(item.requester, userId, t)} size="lg" />
        <span className="we-home-inbox__copy">
          <strong>{item.title}</strong>
          <span className="we-home-inbox__ask">
            <RequesterAsk item={item} userId={userId} />
            {context && <> · {context}</>}
          </span>
        </span>
        <span className="we-home-inbox__when">
          {item.expiresAt && deadline ? (
            <span className="we-home-inbox__deadline" data-tone={deadline.tone}>
              <DeadlineRing deadlineAt={item.expiresAt} startedAt={item.since} now={now} size={30} />
              {deadline.tone !== 'expired' && (
                <span aria-hidden="true">{t(deadline.unit === 'h' ? 'home.inbox.hoursLeft' : 'home.inbox.minutesLeft')}</span>
              )}
            </span>
          ) : waited && <span className="we-home-inbox__waited">{waited}</span>}
          <small>{t(`home.inbox.kind.${kindLabel(item)}`)}</small>
        </span>
      </button>
    </li>
  )
}

export function HomeDecisionInbox({
  read,
  userId,
  selectedKey,
  onSelect,
  setup,
  onOpenActivity,
}: {
  read: NeedsYouRead
  userId: string | null
  /** The decision shown beside the list. */
  selectedKey: string | null
  onSelect: (item: NeedsYouItem) => void
  /** Pending setup step, ranked after the decisions. */
  setup?: ReactNode
  onOpenActivity: () => void
}) {
  const { t } = useT()
  const headingId = useId()
  const listRef = useRef<HTMLDivElement>(null)
  const [filter, setFilter] = useState<InboxFilter>('all')
  const items = read.status === 'ready' ? read.inbox.items : []
  const now = useNow(items.length > 0)
  const counts = filterCounts(items)
  const active = counts[filter] > 0 ? filter : 'all'
  const sections = sectionInbox(items, active)
  const visible = [...sections.closing, ...sections.open]
  const keys = visible.map(decisionKey)
  const firstVisible = visible[0]

  // A decided pick falls back to the first row this filter shows, never to one it hides.
  useEffect(() => {
    if (firstVisible && (selectedKey === null || !keys.includes(selectedKey))) onSelect(firstVisible)
  })

  const move = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.altKey || event.ctrlKey || event.metaKey) return
    const key = event.key.toLowerCase()
    if (key !== 'j' && key !== 'k') return
    event.preventDefault()
    const next = step(keys, selectedKey, key === 'j' ? 1 : -1)
    const item = visible.find((candidate) => decisionKey(candidate) === next)
    if (!item || !next) return
    onSelect(item)
    listRef.current?.querySelector<HTMLElement>(`[data-decision-key="${CSS.escape(next)}"]`)?.focus()
  }

  const section = (id: 'closing' | 'open', rows: NeedsYouItem[]) => rows.length > 0 && (
    <div className="we-home-inbox__section" data-testid={`home-inbox-section-${id}`}>
      <h3>
        {t(`home.inbox.section.${id}`)}
        <span>{t(`home.inbox.section.${id}Hint`)}</span>
      </h3>
      <ul>
        {rows.map((item) => (
          <DecisionRow
            key={decisionKey(item)}
            item={item}
            userId={userId}
            now={now}
            selected={decisionKey(item) === selectedKey}
            onSelect={() => onSelect(item)}
          />
        ))}
      </ul>
    </div>
  )

  const decided = read.status === 'ready' ? read.inbox.decidedToday : null
  return (
    <section className="we-card we-home-inbox" aria-labelledby={headingId} data-testid="home-decision-inbox">
      <h2 id={headingId} className="we-sr-only">{t('home.inbox.title')}</h2>
      {read.status === 'ready' && items.length > 0 && (
        <div className="we-home-inbox__filters" role="group" aria-label={t('home.inbox.filters')}>
          {INBOX_FILTERS.map((id) => (
            <button
              key={id}
              type="button"
              className="we-home-inbox__chip"
              aria-pressed={active === id}
              disabled={counts[id] === 0}
              onClick={() => {
                setFilter(id)
                // The decision beside the list follows the filter to its first row.
                const first = firstDecision(items, id)
                if (first) onSelect(first)
              }}
              data-testid={`home-inbox-filter-${id}`}
            >
              {t(`home.inbox.filter.${id}`)} <span className="we-home-inbox__count">{counts[id]}</span>
            </button>
          ))}
        </div>
      )}

      {read.status === 'loading' ? (
        <div className="we-home-inbox__state" role="status">
          <LoaderCircle className="we-home-inbox__spinner" size={18} aria-hidden="true" />
          <span>{t('home.inbox.loading')}</span>
        </div>
      ) : read.status === 'error' ? (
        <StatusSummary
          className="we-home-inbox__status"
          role="status"
          tone="warning"
          icon={<AlertTriangle size={20} />}
          title={t('home.inbox.errorTitle')}
          description={t('home.inbox.errorBody')}
        />
      ) : items.length === 0 ? (
        <div className="we-home-inbox__clear" data-testid="home-priority-clear">
          <span aria-hidden="true"><CheckCircle2 size={20} /></span>
          <div>
            <strong>{t('home.priority.clearTitle')}</strong>
            <p>{t('home.inbox.clearBody')}</p>
          </div>
          <Button type="button" variant="primary" size="sm" onClick={onOpenActivity} trailingIcon={<ArrowRight size={14} />}>
            {t('workspace.destination.activity.label')}
          </Button>
        </div>
      ) : (
        <div className="we-home-inbox__list" ref={listRef} onKeyDown={move} data-testid="home-inbox-list">
          {section('closing', sections.closing)}
          {section('open', sections.open)}
        </div>
      )}

      {setup && <div className="we-home-inbox__setup">{setup}</div>}

      {decided && (
        <footer className="we-home-inbox__foot" data-testid="home-inbox-decided">
          <Check size={14} aria-hidden="true" />
          <span>{t('home.inbox.decided', { count: decided.byYou + decided.byOthers, byYou: decided.byYou, byOthers: decided.byOthers })}</span>
          {items.length > 1 && (
            <span className="we-home-inbox__keys" aria-hidden="true"><kbd>J</kbd><kbd>K</kbd>{t('home.inbox.move')}</span>
          )}
        </footer>
      )}
    </section>
  )
}
