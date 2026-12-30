import { useId, useState, type ReactNode } from 'react'
import { Check, ChevronRight, Circle, X } from 'lucide-react'

import { api } from '../../api'
import { useNow } from '../../hooks/useNow'
import { useToolApprovalRead, type ToolApprovalRead } from '../../hooks/useToolApprovalRead'
import { useT } from '../../i18n'
import type { Translate } from '../../i18n/resources'
import { actorFromView, shortActorName } from '../../lib/actors'
import type { DecisionActor, NeedsYouItem } from '../../lib/api-types.generated'
import { formatList } from '../../lib/format-list'
import { ExactCall } from '../ExactCall'
import { ActorGlyph } from '../ui/ActorGlyph'
import { clockTime, DecisionActions, DecisionError, useDecide, type ActionSpec } from './decision-detail-parts'

type ToolApprovalItem = Extract<NeedsYouItem, { kind: 'tool_approval' }>
type PriorStep = ToolApprovalRead['priorSteps']['steps'][number]

const MAX_DECIDERS_SHOWN = 3

function shortDigest(digest: string): string {
  return digest.length > 10 ? `${digest.slice(0, 4)}…${digest.slice(-3)}` : digest
}

function named(view: DecisionActor, userId: string | null, t: Translate): string {
  return shortActorName(actorFromView(view, userId, t), t)
}

function StepMark({ status }: { status: PriorStep['status'] }) {
  if (status === 'succeeded') return <Check size={14} aria-hidden="true" className="we-home-detail__mark" data-status="ok" />
  if (status === 'failed' || status === 'cancelled') return <X size={14} aria-hidden="true" className="we-home-detail__mark" data-status="failed" />
  return <Circle size={10} aria-hidden="true" className="we-home-detail__mark" data-status="other" />
}

/** The tool calls the run made before this one, then this call waiting on the viewer. */
function DidFirst({ read, agent }: { read: ToolApprovalRead; agent: boolean }) {
  const { t } = useT()
  const headingId = useId()
  const calls = read.priorSteps.steps.filter((step) => step.tool !== null)
  return (
    <section className="we-home-detail__panel" aria-labelledby={headingId} data-testid="home-detail-did-first">
      <h3 id={headingId}>{t(agent ? 'home.detail.didFirst.agent' : 'home.detail.didFirst.run')}</h3>
      <ul className="we-home-detail__calls">
        {calls.map((step) => (
          <li key={step.nodeId}>
            <StepMark status={step.status} />
            <span className="we-home-detail__call-name">
              <code>{step.tool}</code>
              {step.title !== step.tool && <small>{step.title}</small>}
            </span>
            <span>{t(step.writes ? 'home.detail.didFirst.write' : 'home.detail.didFirst.read')}</span>
          </li>
        ))}
        <li data-waiting="true">
          <span className="we-home-detail__dot" aria-hidden="true" />
          <span className="we-home-detail__call-name"><code>{read.approval.tool}</code></span>
          <span>{t('home.detail.didFirst.waiting')}</span>
        </li>
      </ul>
      {calls.length === 0 && <p className="we-home-detail__muted">{t('home.detail.didFirst.none')}</p>}
    </section>
  )
}

function Deciders({ read, userId }: { read: ToolApprovalRead; userId: string | null }) {
  const { t } = useT()
  const approvers = read.approvers ?? []
  // The viewer first, as "You".
  const ordered = [...approvers].sort((a, b) => Number(b.id === userId) - Number(a.id === userId))
  const names = ordered.map((view) => named(view, userId, t))
  const excluded = read.excluded.filter((entry) => entry.reason !== 'submitter_unknown' && (entry.actor.id === null || entry.actor.id !== userId))
  return (
    <>
      {ordered.length > 0 ? (
        <span>
          <span className="we-home-detail__glyphs" aria-hidden="true">
            {ordered.slice(0, MAX_DECIDERS_SHOWN).map((view, index) => (
              <ActorGlyph key={view.id ?? index} actor={actorFromView(view, userId, t)} size="sm" />
            ))}
          </span>
          <b>{formatList(names, 'disjunction')}</b>
        </span>
      ) : (
        <b>{t('runDecision.trail.waitingForSomeone')}</b>
      )}
      {excluded.length > 0 && (
        <span className="we-home-detail__muted" data-testid="home-detail-excluded">
          {' · '}
          {excluded.map((entry) => t('home.detail.notWho', {
            name: named(entry.actor, userId, t), reason: t(`runDecision.excluded.${entry.reason}`),
          })).join('; ')}
        </span>
      )}
    </>
  )
}

function Disclosure({ title, summary, testId, children }: { title: string; summary: string; testId: string; children: ReactNode | null }) {
  if (!children) {
    return (
      <div className="we-home-detail__disclosure" data-empty="true" data-testid={testId}>
        <span className="we-home-detail__summary"><b>{title}</b><span>{summary}</span></span>
      </div>
    )
  }
  return (
    <details className="we-home-detail__disclosure" data-testid={testId}>
      <summary className="we-home-detail__summary">
        <ChevronRight size={14} aria-hidden="true" />
        <b>{title}</b>
        <span>{summary}</span>
      </summary>
      <div className="we-home-detail__disclosure-body">{children}</div>
    </details>
  )
}

function Earlier({ read, userId }: { read: ToolApprovalRead; userId: string | null }) {
  const { t } = useT()
  const { approved, denied, recent } = read.earlierDecisions
  const summary = approved + denied === 0
    ? t('home.detail.earlier.none')
    : t('home.detail.earlier.counts', { approved, denied })
  return (
    <Disclosure title={t('home.detail.earlier.title')} summary={summary} testId="home-detail-earlier">
      {recent.length > 0 && (
        <ul className="we-home-detail__history">
          {recent.map((entry) => (
            <li key={`${entry.runId}:${entry.decidedAt}`}>
              <span data-status={entry.status}>{t(`home.detail.earlier.${entry.status}`)}</span>
              <span>{named(entry.decidedBy, userId, t)}</span>
              <time dateTime={entry.decidedAt}>{clockTime(entry.decidedAt, true)}</time>
            </li>
          ))}
        </ul>
      )}
    </Disclosure>
  )
}

function HowHere({ read }: { read: ToolApprovalRead }) {
  const { t } = useT()
  const { steps, total } = read.priorSteps
  return (
    <Disclosure title={t('home.detail.howHere.title')} summary={t('home.detail.howHere.count', { count: total })} testId="home-detail-how-here">
      {steps.length > 0 && (
        <ol className="we-home-detail__history">
          {total > steps.length && <li className="we-home-detail__muted">{t('home.detail.howHere.more', { count: total - steps.length })}</li>}
          {steps.map((step) => (
            <li key={step.nodeId}>
              <StepMark status={step.status} />
              <span>{step.title}</span>
              <time dateTime={step.finishedAt}>{clockTime(step.finishedAt)}</time>
            </li>
          ))}
        </ol>
      )}
    </Disclosure>
  )
}

/** Who took the decision once it is no longer open. */
function Outcome({ read, status, userId }: { read: ToolApprovalRead; status: ToolApprovalRead['approval']['status']; userId: string | null }) {
  const { t } = useT()
  const { decidedBy, decidedAt } = read.approval
  if (status === 'expired') return <p className="we-home-detail__outcome" role="status" data-testid="home-detail-outcome">{t('home.detail.outcome.expired')}</p>
  return (
    <p className="we-home-detail__outcome" role="status" data-status={status} data-testid="home-detail-outcome">
      {t(`home.detail.outcome.${status === 'approved' ? 'approved' : 'denied'}`, {
        name: decidedBy ? named(decidedBy, userId, t) : t('home.detail.someone'),
        time: decidedAt ? clockTime(decidedAt) : '',
      })}
    </p>
  )
}

export function HomeToolApprovalDetail({ item, userId, open }: { item: ToolApprovalItem; userId: string | null; open?: ActionSpec }) {
  const { t } = useT()
  const [refresh, setRefresh] = useState(0)
  const { read, failed } = useToolApprovalRead(item.id, refresh)
  const callId = useId()
  const now = useNow()
  // The read is a snapshot: once the deadline passes, the request is denied whatever it said.
  const status = read && read.approval.status === 'pending' && Date.parse(read.approval.expiresAt) <= now ? 'expired' : read?.approval.status
  const { error, decide, action } = useDecide(item)
  const agent = item.requester.kind === 'agent'

  const run = async (choice: 'approve' | 'deny') => {
    if (!read) return
    const call = read.approval
    // Bound to the parameters on screen through the digest of the read that rendered them.
    await decide(choice, () => api('/runs/tool-approvals/decide', {
      method: 'POST', body: JSON.stringify({ approvalId: call.id, paramsDigest: call.paramsDigest, decision: choice }),
    }), t('toasts.toolApprovalFailed'))
    // Either way the read now names who decided.
    setRefresh((count) => count + 1)
  }

  const barred = read?.excluded.find((entry) => entry.reason === 'submitter_unknown')
    ?? read?.excluded.find((entry) => entry.actor.id !== null && entry.actor.id === userId)
  const actions = !read ? (
    <DecisionActions
      approve={{ label: t('home.detail.approve'), onClick: () => undefined, disabled: true, testId: 'home-detail-approve' }}
      open={open}
    />
  ) : status !== 'pending' ? (
    <>
      <Outcome read={read} status={status ?? 'expired'} userId={userId} />
      <DecisionActions open={open} />
    </>
  ) : read.canDecide ? (
    <DecisionActions
      approve={action('approve', () => void run('approve'))}
      deny={action('deny', () => void run('deny'))}
      open={open}
      note={t('home.detail.firstWins')}
    />
  ) : (
    <DecisionActions open={open} note={<span data-testid="home-detail-not-yours">{t(`runDecision.notYours.${barred?.reason ?? 'default'}`)}</span>} />
  )

  return (
    <>
      {read ? (
        <>
          <div className="we-home-detail__evidence">
            <section className="we-home-detail__panel" aria-labelledby={callId}>
              <header>
                <h3 id={callId}>{t('home.detail.call.title')}</h3>
                <span className="we-home-detail__digest" title={read.approval.paramsDigest} data-testid="home-detail-digest">
                  {t('home.detail.call.digest', { digest: shortDigest(read.approval.paramsDigest) })}
                </span>
              </header>
              <ExactCall tool={read.approval.tool} params={read.approval.params} masked={read.approval.maskedPaths} testId="home-detail-call" />
              <p className="we-home-detail__muted">{t('home.detail.call.binding')}</p>
            </section>
            <DidFirst read={read} agent={agent} />
          </div>
          <dl className="we-home-detail__facts">
            <div data-testid="home-detail-deciders">
              <dt>{t('home.detail.whoDecides')}</dt>
              <dd><Deciders read={read} userId={userId} /></dd>
            </div>
            <div data-testid="home-detail-if-denied">
              <dt>{t('home.detail.ifDenied.title')}</dt>
              <dd>{t(`home.detail.ifDenied.${read.ifDenied}`)}</dd>
            </div>
          </dl>
          <div className="we-home-detail__disclosures">
            <Earlier read={read} userId={userId} />
            <HowHere read={read} />
          </div>
        </>
      ) : failed ? (
        <p className="we-home-detail__error" role="alert" data-testid="home-detail-read-failed">{t('home.detail.readFailed')}</p>
      ) : (
        <p className="we-home-detail__loading" role="status">{t('common.loading')}</p>
      )}
      <DecisionError error={error} />
      {actions}
    </>
  )
}
