/**
 * The selected decision beside the inbox: what is asked, by whom, until when,
 * and the answer itself. Approvals are decided here; forms, agent drafts and
 * handoffs open their own answer in the same pane.
 *
 * Invariant: the first decision wins on the server; a refused one re-reads
 * the request so the pane shows who decided it.
 */

import { Suspense, useId } from 'react'

import { contractApi } from '../../api'
import { isPostResumeResponse } from '../../lib/api-guards/operations/PostResume'
import { useNow } from '../../hooks/useNow'
import { useT } from '../../i18n'
import type { Translate } from '../../i18n/resources'
import { actorFromView, shortActorName } from '../../lib/actors'
import { isPostAgentSessionsGatesGateIdDecideResponse } from '../../lib/api-guards/operations/PostAgentSessionsGatesGateIdDecide'
import type { NeedsYouItem } from '../../lib/api-types.generated'
import type { ActiveTab } from '../../types'
import { ActorGlyph } from '../ui/ActorGlyph'
import { DeadlineRing, requestDeadlineState } from '../ui/DeadlineRing'
import type { HomeDraftReview } from '../RecoveryCenterPanel'
import { clockTime, DecisionActions, DecisionError, useDecide, type ActionSpec } from './decision-detail-parts'
import { contextName, decisionKey, decisionTarget, familyOf } from './decision-inbox-model'
import { HomeFormAnswer, HomeHandoffAnswer, HomePublishAnswer } from './HomeDecisionAnswers'
import { HomeToolApprovalDetail } from './HomeToolApprovalDetail'
import './home-decision-detail.css'

export type HomeDecisionDetailProps = {
  item: NeedsYouItem
  userId: string | null
  /** Opens the place the decision lives outside Home. */
  onOpen: (item: NeedsYouItem) => void
  onOpenRun: (id: string, targetTab?: ActiveTab) => void | Promise<void>
  draftReview: HomeDraftReview
}

function question(item: NeedsYouItem, t: Translate): string {
  const family = familyOf(item)
  if (family === 'handoff' || family === 'form') return item.title
  if (family === 'draft') return t('home.detail.question.publish', { title: item.title })
  return t('runDecision.question.tool', { title: item.title })
}

/** What the deadline does, as the request's own timeout rule says. */
function untilKey(onTimeout: string | null): string {
  switch (onTimeout) {
    case 'auto_reject': return 'home.detail.until.denied'
    case 'fail': return 'home.detail.until.fails'
    case 'escalate': return 'home.detail.until.escalates'
    case 'expire': return 'home.detail.until.expires'
    default: return 'home.detail.until.plain'
  }
}

function Deadline({ item }: { item: NeedsYouItem }) {
  const { t } = useT()
  const now = useNow()
  if (!item.expiresAt) return null
  const state = requestDeadlineState(item.expiresAt, item.since, now)
  const live = state && state.tone !== 'expired'
  return (
    <div className="we-home-detail__deadline" data-tone={state?.tone}>
      <DeadlineRing
        deadlineAt={item.expiresAt}
        startedAt={item.since}
        now={now}
        size={72}
        expiredLabel={t(item.onTimeout === 'auto_reject' ? 'deadline.expiredDenied' : 'deadline.expired')}
        testId="home-detail-deadline"
      />
      {live && (
        <p>
          <strong>{t(state.unit === 'h' ? 'home.detail.hoursLeft' : 'home.detail.minutesLeft', { count: state.value })}</strong>
          <span data-testid="home-detail-until">{t(untilKey(item.onTimeout), { time: clockTime(item.expiresAt) })}</span>
        </p>
      )}
    </div>
  )
}

/** Who asks, named once, in the voice of their kind. */
function Who({ item, userId }: { item: NeedsYouItem; userId: string | null }) {
  const { t } = useT()
  const requester = actorFromView(item.requester, userId, t)
  return <b className="we-home-detail__who" data-kind={requester.kind}>{shortActorName(requester, t)}</b>
}

function Ask({ item, userId }: { item: NeedsYouItem; userId: string | null }) {
  const { t } = useT()
  const context = contextName(item)
  const where = context ? <> {t('home.detail.ask.in', { workflow: context })}</> : null
  switch (item.kind) {
    case 'tool_approval':
      return (
        <>
          <Who item={item} userId={userId} /> {t('home.detail.ask.wantsToRun')} <code>{item.tool}</code>{where}.{' '}
          {t('home.detail.ask.ifApproved')} <strong>{t('home.detail.ask.onceExactly')}</strong>
        </>
      )
    case 'agent_gate':
      return (
        <>
          <Who item={item} userId={userId} /> {t('home.detail.ask.wantsToRun')} <code>{item.tool}</code> {t('home.detail.ask.inSession')}{' '}
          {t('home.detail.ask.gateOnce')}
          {item.assignee && (
            <>{' '}
              <span className="we-pill" data-tone={item.assignee.id === userId ? 'info' : 'neutral'} data-testid="home-detail-assignee">
                {item.assignee.id === userId
                  ? t('home.detail.ask.assignedToYou')
                  : t('home.detail.ask.assignedTo', { name: shortActorName(actorFromView(item.assignee, userId, t), t) })}
              </span>
            </>
          )}
        </>
      )
    case 'approval':
      return <>{t('home.detail.ask.step')}{where}. {t('home.detail.ask.startedBy')} <Who item={item} userId={userId} />.</>
    case 'recovery_patch':
      return <><Who item={item} userId={userId} /> {t('home.detail.ask.patch')}{where}. {t('home.detail.ask.patchWhere')}</>
    case 'publish_request':
      return <><Who item={item} userId={userId} /> {t('home.detail.ask.draft')}</>
    case 'handoff':
      return <><Who item={item} userId={userId} /> {t('home.detail.ask.handoff')}{where}.</>
    case 'human_form':
      return <>{t('home.detail.ask.form')}{where}. {t('home.detail.ask.formThen')}</>
  }
}

type RunStepItem = Extract<NeedsYouItem, { kind: 'approval' | 'human_form' }>

function GateAnswer({ item, open }: { item: Extract<NeedsYouItem, { kind: 'agent_gate' }>; open?: ActionSpec }) {
  const { t } = useT()
  const { error, decide, action } = useDecide(item)
  const run = (choice: 'approve' | 'deny') => void decide(choice, () => contractApi('POST /agent-sessions/gates/{gateId}/decide',
    `/v1/agent-sessions/gates/${encodeURIComponent(item.id)}/decide`, { decision: choice }, { guard: isPostAgentSessionsGatesGateIdDecideResponse }), t('toasts.toolApprovalFailed'))
  return (
    <>
      <DecisionError error={error} />
      <DecisionActions approve={action('approve', () => run('approve'))} deny={action('deny', () => run('deny'))} open={open} note={t('home.detail.firstWins')} />
    </>
  )
}

function StepApprovalAnswer({ item, open }: { item: RunStepItem; open?: ActionSpec }) {
  const { t } = useT()
  const { error, decide, action } = useDecide(item)
  const approve = () => void decide('approve', () => contractApi('POST /resume', '/v1/resume',
    { runId: item.runId, nodeId: item.nodeId }, { guard: isPostResumeResponse }), t('toasts.resumeFailed'))
  return (
    <>
      <DecisionError error={error} />
      <DecisionActions approve={action('approve', approve)} open={open} note={t('home.detail.firstWins')} />
    </>
  )
}

export function HomeDecisionDetail({ item, userId, onOpen, onOpenRun, draftReview }: HomeDecisionDetailProps) {
  const { t } = useT()
  const titleId = useId()
  const requester = actorFromView(item.requester, userId, t)
  const family = familyOf(item)
  const target = decisionTarget(item)
  // Drafts are reviewed in the pane; every other target has one way out.
  const open: ActionSpec | undefined = target && target.kind !== 'draft'
    ? { label: t(`home.detail.open.${target.kind}`), onClick: () => onOpen(item), testId: 'home-detail-open' }
    : undefined

  const answer = (() => {
    switch (item.kind) {
      case 'tool_approval': return <HomeToolApprovalDetail item={item} userId={userId} open={open} />
      case 'agent_gate': return <GateAnswer item={item} open={open} />
      case 'approval': return <StepApprovalAnswer item={item} open={open} />
      case 'recovery_patch': return <DecisionActions open={open} />
      case 'human_form': return <HomeFormAnswer item={item} open={open} />
      case 'handoff': return <HomeHandoffAnswer item={item} />
      case 'publish_request': return <HomePublishAnswer item={item} review={draftReview} onOpenRun={onOpenRun} />
    }
  })()

  return (
    <section className="we-card we-home-detail" aria-labelledby={titleId} data-testid="home-decision-detail" data-decision-key={decisionKey(item)}>
      <header className="we-home-detail__head">
        <div>
          <p className="we-home-detail__kind" data-testid="home-detail-kind">{t(`home.detail.kind.${family}`)}</p>
          <h2 id={titleId} data-testid="home-detail-question">{question(item, t)}</h2>
        </div>
        <Deadline item={item} />
      </header>
      <p className="we-home-detail__ask" data-testid="home-detail-ask">
        <ActorGlyph actor={requester} size="md" />
        <span><Ask item={item} userId={userId} /></span>
      </p>
      <Suspense fallback={<p className="we-home-detail__loading" role="status">{t('common.loading')}</p>}>
        {answer}
      </Suspense>
    </section>
  )
}
