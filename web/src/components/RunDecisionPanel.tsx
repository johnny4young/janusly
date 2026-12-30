/**
 * The decision a waiting run asks for, beside its tabs: the question, its
 * deadline, Approve and Deny, how the run got here and the exact call.
 *
 * Invariants:
 * - A tool approval is decided on the parameters shown: the decision carries
 *   the digest of the read that rendered them.
 * - Who may decide comes from the server's read; until it answers, the run
 *   map's policy-aware "needs you" decides, and before that the run row's
 *   requesters keep the viewer from deciding their own request.
 */

import { memo, useId, type ReactNode } from 'react'
import { ChevronRight } from 'lucide-react'

import { formatCompactDuration } from '../constants'
import { useNow } from '../hooks/useNow'
import { useRunActivity } from '../hooks/useRunActivity'
import { useRunMap } from '../hooks/useRunMap'
import { useToolApprovalRead, type ToolApprovalRead } from '../hooks/useToolApprovalRead'
import { useT } from '../i18n'
import type { Translate } from '../i18n/resources'
import { getResolvedLocale } from '../i18n/runtime'
import { actorFromRunView, actorFromView, actorName, PERSON_ACTOR, SYSTEM_ACTOR, type Actor } from '../lib/actors'
import type { DecisionActor } from '../lib/api-types.generated'
import { formatList } from '../lib/format-list'
import { readHumanFormWaiting } from '../lib/human-form-waiting'
import type { RunMap } from '../run-map'
import {
  getRunWaitingInfo,
  getToolApprovalRequest,
  type RunWaitKind,
  type RunWaitingInfo,
  type ToolApprovalDecision,
  type ToolApprovalRequest,
} from '../run-observability'
import { useWorkflowStore } from '../store'
import type { RunNode } from '../types'
import { ActorGlyph } from './ui/ActorGlyph'
import { Button } from './ui/Button'
import { DeadlineRing } from './ui/DeadlineRing'
import { ExactCall } from './ExactCall'
import './RunDecisionPanel.css'

type WriteLease = NonNullable<RunMap['nodes'][number]['writeLease']>

export type RunDecisionPanelProps = {
  runId: string
  /** The run's waiting steps, in run order. */
  nodes: RunNode[]
  userId: string | null
  canStartRuns: boolean
  onApproveNode: (nodeId: string, toolDecision?: ToolApprovalDecision) => void | Promise<void>
  onOpenForm: (nodeId: string) => void
  /** A and D decide a lone tool approval; the run page owns the keys. */
  shortcuts?: boolean
  /** A step's readable name; its id when omitted. */
  stepTitle?: (nodeId: string) => string
}

/** Every step the run waits at, each with the question it asks. */
export const RunDecisionPanel = memo(function RunDecisionPanel({ runId, nodes, shortcuts = false, ...rest }: RunDecisionPanelProps) {
  const { t } = useT()
  const setActiveTab = useWorkflowStore(state => state.setActiveTab)
  const headingId = useId()
  const snapshot = useRunMap(runId)
  const activity = useRunActivity(runId)
  const watchers = watchingAgents(activity, rest.userId, t)
  return (
    <section
      tabIndex={-1}
      className="we-card we-run-decision"
      aria-labelledby={headingId}
      data-testid="waiting-steps"
    >
      <h2 id={headingId} className="we-sr-only">{t('runDecision.title')}</h2>
      {nodes.map(node => {
        const mapNode = snapshot?.map.nodes.find(entry => entry.nodeId === node.nodeId)
        return (
          <DecisionBlock
            key={node.nodeId}
            node={node}
            lease={mapNode?.writeLease ?? null}
            needsYou={mapNode ? mapNode.needsYou : null}
            shortcuts={shortcuts && nodes.length === 1}
            {...rest}
          />
        )
      })}
      <div className="we-run-decision__footer">
        {watchers.length > 0 && (
          <p className="we-run-decision__watchers" data-testid="run-decision-watchers">
            <ActorGlyph actor={watchers[0]!.actor} size="sm" />
            <span>
              {watchers.map(watcher => (
                <span key={watcher.id}>
                  <b className="we-run-decision__agent">{watcher.name}</b>{' '}
                  {t('runDecision.watcherReads', { count: watcher.reads })}{' '}
                </span>
              ))}
              {t('runDecision.agentsCannotApprove')}
            </span>
          </p>
        )}
        <Button variant="ghost" size="sm" className="we-run-decision__inbox" data-testid="run-decision-open-inbox" onClick={() => setActiveTab('home')}>
          {t('runDecision.openInbox')}
        </Button>
      </div>
    </section>
  )
})

type BlockProps = Omit<RunDecisionPanelProps, 'runId' | 'nodes'> & {
  node: RunNode
  lease: WriteLease | null
  /** The run map's policy-aware "needs you"; null until the map is read. */
  needsYou: boolean | null
}

function DecisionBlock({ node, lease, needsYou, userId, canStartRuns, onApproveNode, onOpenForm, shortcuts, stepTitle = String }: BlockProps) {
  const { t } = useT()
  const titleId = useId()
  const waiting = getRunWaitingInfo(node)
  const snapshot = getToolApprovalRequest(node)
  // The run map counts deciders live; the wait metadata is the request-time count.
  const request = snapshot && lease?.deciders != null ? { ...snapshot, eligibleApprovers: lease.deciders } : snapshot
  // Read again only when the request or who may decide it changes.
  const { read: detail } = useToolApprovalRead(request?.approvalId ?? null, `${request?.paramsDigest}:${request?.eligibleApprovers}`)
  const call = detail?.approval ?? request
  const nodeId = node.nodeId
  const ring = waiting.deadlineAt && waiting.timeoutState !== 'escalated'
  const name = stepTitle(nodeId)
  const step = detail?.approval.title ?? request?.tool ?? waiting.title ?? name

  return (
    <article className="we-run-decision__block" data-wait-kind={waiting.kind} aria-labelledby={titleId} data-testid={`waiting-step-${nodeId}`}>
      <div className="we-run-decision__head">
        <div>
          <p className="we-run-decision__kicker">{t('runDecision.waitingAt', { step: request ? step : name })}</p>
          <h3 id={titleId} className="we-run-decision__question" data-testid={request ? `tool-approval-tool-${nodeId}` : undefined}>
            {request ? t('runDecision.question.tool', { title: step }) : waiting.title ?? t(`runDecision.question.${waiting.kind}`)}
          </h3>
          {waiting.description && <p className="we-run-decision__description">{waiting.description}</p>}
        </div>
        {ring && (
          <DeadlineRing
            deadlineAt={waiting.deadlineAt!}
            startedAt={waiting.waitingSince}
            size={60}
            expiredLabel={t(waiting.onTimeout === 'auto_reject' ? 'deadline.expiredDenied' : 'rightPanel.runs.approvalDeadlineDue')}
            testId={`waiting-deadline-${nodeId}`}
          />
        )}
      </div>

      <Actions
        node={node}
        waiting={waiting}
        request={request}
        detail={detail}
        needsYou={needsYou}
        userId={userId}
        canStartRuns={canStartRuns}
        onApproveNode={onApproveNode}
        onOpenForm={onOpenForm}
        step={step}
        shortcuts={shortcuts}
      />
      <Timing nodeId={nodeId} waiting={waiting} />

      {request && call && (
        <>
          {detail && <Trail request={request} detail={detail} userId={userId} />}
          <ExactCall label={t('rightPanel.runs.toolApproval.params')} tool={request.tool} params={call.params} masked={call.maskedPaths} testId={`tool-approval-params-${nodeId}`} />
          {lease && <WriteAttempts lease={lease} />}
        </>
      )}
    </article>
  )
}

type ActionsProps = Pick<BlockProps, 'node' | 'needsYou' | 'userId' | 'canStartRuns' | 'onApproveNode' | 'onOpenForm' | 'shortcuts'> & {
  waiting: RunWaitingInfo
  request: ToolApprovalRequest | null
  detail: ToolApprovalRead | null
  step: string
}

function Actions({ node, waiting, request, detail, needsYou, userId, canStartRuns, onApproveNode, onOpenForm, step, shortcuts }: ActionsProps) {
  const { t } = useT()
  const nodeId = node.nodeId
  if (request) {
    const noEligible = !detail?.canDecide && (detail ? (detail.approvers?.length ?? 1) === 0 : request.eligibleApprovers === 0)
    // Without a submitter nobody can decide, even when the approvers are hidden from the viewer.
    const unknown = detail?.excluded.some(entry => entry.reason === 'submitter_unknown')
    if (noEligible || unknown) {
      return (
        <p className="we-run-decision__note" data-testid={`tool-approval-no-eligible-${nodeId}`}>
          {t(unknown ? 'runDecision.notYours.submitter_unknown' : 'rightPanel.runs.toolApproval.noEligible')}
        </p>
      )
    }
    const requested = Boolean(userId && request.requesterIds.includes(userId))
    const canDecide = canStartRuns && (detail ? detail.canDecide : needsYou ?? !requested)
    if (!canDecide) {
      const self = detail?.excluded.find(entry => entry.actor.id !== null && entry.actor.id === userId)
      if (!self && !requested) return null
      return (
        <p className="we-run-decision__note" data-testid={`tool-approval-not-yours-${nodeId}`}>
          {t(`runDecision.notYours.${self?.reason ?? 'default'}`)}
        </p>
      )
    }
    // Bound to the parameters on screen: the read's digest once it rendered them.
    const decision = (choice: 'approve' | 'deny') => onApproveNode(nodeId, {
      approvalId: request.approvalId,
      paramsDigest: (detail?.approval ?? request).paramsDigest,
      decision: choice,
    })
    return (
      <div className="we-run-decision__actions">
        <Button
          variant="primary"
          className="we-run-decision__approve"
          data-testid={`tool-approval-approve-${nodeId}`}
          onClick={() => decision('approve')}
          {...keyHint(shortcuts, 'a')}
        >
          {t('runDecision.approveStep', { title: step })}
        </Button>
        <Button
          variant="danger-outline"
          className="we-run-decision__deny"
          data-testid={`tool-approval-deny-${nodeId}`}
          onClick={() => decision('deny')}
          {...keyHint(shortcuts, 'd')}
        >
          {t('rightPanel.runs.toolApproval.deny')}
        </Button>
      </div>
    )
  }
  // Only the child run finishing may resume a subworkflow wait: a manual resume would break the join.
  if (!canStartRuns || waiting.kind === 'subworkflow') {
    return <p className="we-run-decision__note">{t('rightPanel.runs.waitAutomatic')}</p>
  }
  // A form without its schema or resume token falls back to a plain resume.
  const form = waiting.kind === 'human_form' && readHumanFormWaiting(node) !== null
  return (
    <div className="we-run-decision__actions">
      <Button
        variant={form || waiting.kind === 'approval' ? 'primary' : undefined}
        className="we-run-decision__approve"
        onClick={() => (form ? onOpenForm(nodeId) : onApproveNode(nodeId))}
      >
        {t(form ? 'rightPanel.runs.fillForm' : resumeLabelKey(waiting.kind), { nodeId })}
      </Button>
    </div>
  )
}

/** The page's key for an action, announced to assistive tech and shown as a chip. */
function keyHint(on: boolean | undefined, key: 'a' | 'd') {
  return on
    ? { 'aria-keyshortcuts': key, trailingIcon: <kbd className="we-run-decision__key" aria-hidden="true">{key.toUpperCase()}</kbd> }
    : {}
}

function resumeLabelKey(kind: RunWaitKind): string {
  if (kind === 'approval') return 'rightPanel.runs.approveAndResume'
  if (kind === 'timer') return 'rightPanel.runs.resumeNow'
  if (kind === 'webhook') return 'rightPanel.runs.resumeManually'
  return 'rightPanel.runs.resume'
}

/** What the deadline does, or how long the step has waited when nothing is due. */
function Timing({ nodeId, waiting }: { nodeId: string; waiting: RunWaitingInfo }) {
  const { t } = useT()
  const now = useNow()
  const deadlineMs = waiting.deadlineAt ? Date.parse(waiting.deadlineAt) : Number.NaN
  const sinceMs = waiting.waitingSince ? Date.parse(waiting.waitingSince) : Number.NaN
  const wakeMs = waiting.wakeAt ? Date.parse(waiting.wakeAt) : Number.NaN
  const escalated = waiting.timeoutState === 'escalated'
  const owner = waiting.assignee
    ? escalated
      ? t('rightPanel.runs.approvalEscalated', { previous: waiting.escalatedFrom ?? t('rightPanel.runs.unassigned'), assignee: waiting.assignee })
      : t('rightPanel.runs.approvalAssignee', { assignee: waiting.assignee })
    : null
  const lines: ReactNode[] = []
  if (Number.isFinite(deadlineMs) && deadlineMs > now && !escalated) {
    const time = new Date(deadlineMs).toLocaleTimeString(getResolvedLocale(), { hour: '2-digit', minute: '2-digit' })
    lines.push(<span key="deadline" data-testid={`waiting-deadline-sentence-${nodeId}`}>{deadlineSentence(waiting, time, t)}</span>)
  } else if (Number.isFinite(sinceMs)) {
    lines.push(<span key="since">{t('rightPanel.runs.waitingFor', { duration: formatCompactDuration(Math.max(0, now - sinceMs)) })}</span>)
  }
  if (Number.isFinite(wakeMs)) {
    lines.push(<span key="wake">{wakeMs <= now ? t('rightPanel.runs.wakeDue') : t('rightPanel.runs.wakesIn', { duration: formatCompactDuration(wakeMs - now) })}</span>)
  }
  if (owner) lines.push(<span key="owner" data-testid={`waiting-owner-${nodeId}`}>{owner}</span>)
  const announce = waiting.kind === 'approval'
  if (lines.length === 0 && !announce) return null
  return (
    <p className="we-run-decision__timing">
      {lines}
      {announce && (
        <span className="we-sr-only" role="status" aria-live="polite" aria-atomic="true" data-testid={`waiting-owner-announcement-${nodeId}`}>
          {escalated ? owner : ''}
        </span>
      )}
    </p>
  )
}

function deadlineSentence(waiting: RunWaitingInfo, time: string, t: Translate): string {
  switch (waiting.onTimeout) {
    case 'auto_reject': return t('runDecision.deadline.denied', { time })
    case 'fail': return t('runDecision.deadline.fails', { time })
    case 'escalate': return waiting.escalateTo
      ? t('runDecision.deadline.escalates', { time, assignee: waiting.escalateTo })
      : t('runDecision.deadline.due', { time })
    default: return t('runDecision.deadline.due', { time })
  }
}

/** How the call came to wait: who asked, why it was held, who may decide and what happens next. */
function Trail({ request, detail, userId }: { request: ToolApprovalRequest; detail: ToolApprovalRead; userId: string | null }) {
  const { t } = useT()
  const requester = actorFromView(detail.approval.requester, userId, t)
  const at = new Date(detail.approval.createdAt).toLocaleTimeString(getResolvedLocale(), { hour: '2-digit', minute: '2-digit', second: '2-digit' })
  const reads = detail.priorSteps.steps.filter(step => step.tool !== null && !step.writes).length
  const asked = [at]
  if (reads > 0) asked.push(t('runDecision.trail.afterReads', { count: reads }))
  if (requester.kind === 'agent') asked.push(t('runDecision.trail.agentCannotWrite'))
  const named = (view: DecisionActor) => (
    view.id !== null && view.id === userId ? t('runDecision.trail.you') : actorName(actorFromView(view, userId, t), t)
  )
  const approvers = detail.approvers?.map(named)
  const deciders = approvers && approvers.length > 0
    ? t('runDecision.trail.waitingFor', { names: formatList(approvers, 'disjunction') })
    : request.eligibleApprovers === null
      ? t('runDecision.trail.waitingForSomeone')
      : request.eligibleApprovers === 0
        ? t('runDecision.trail.waitingForNobody')
        : t('runDecision.trail.waitingForCount', { count: request.eligibleApprovers })
  // The viewer's own exclusion, or a missing submitter, is the note under the actions.
  const excluded = detail.excluded
    .filter(entry => entry.reason !== 'submitter_unknown')
    .filter(entry => entry.actor.id === null || entry.actor.id !== userId)
    .map(entry => t('runDecision.trail.excludedOne', { name: named(entry.actor), reason: t(`runDecision.excluded.${entry.reason}`) }))
  return (
    <section className="we-run-decision__trail" aria-label={t('runDecision.trail.title')}>
      <h4>{t('runDecision.trail.title')}</h4>
      <ol>
        <TrailStep actor={requester} detail={asked.join(' · ')}>
          <b className={requester.kind === 'agent' ? 'we-run-decision__agent' : undefined}>{actorName(requester, t)}</b>{' '}
          {t('runDecision.trail.askedToRun')} <code>{request.tool}</code>
        </TrailStep>
        <TrailStep actor={SYSTEM_ACTOR} detail={t('runDecision.trail.heldWhy', { tool: request.tool })}>
          {t('runDecision.trail.held')}
        </TrailStep>
        <TrailStep actor={PERSON_ACTOR} detail={excluded.join('; ') || null} testId="run-decision-deciders">
          {deciders}
        </TrailStep>
        <TrailStep actor={SYSTEM_ACTOR} detail={t(`runDecision.trail.ifDenied.${detail.ifDenied}`)} next>
          {t('runDecision.trail.then')}
        </TrailStep>
      </ol>
    </section>
  )
}

function TrailStep({ actor, detail, next, testId, children }: { actor: Actor; detail: string | null; next?: boolean; testId?: string; children: ReactNode }) {
  return (
    <li className="we-run-decision__step" data-next={next || undefined} data-testid={testId}>
      <ActorGlyph actor={actor} size="sm" />
      <div>
        <p>{children}</p>
        {detail && <small>{detail}</small>}
      </div>
    </li>
  )
}

function WriteAttempts({ lease }: { lease: WriteLease }) {
  const { t } = useT()
  return (
    <details className="we-run-decision__lease" data-testid="run-decision-write-attempts">
      <summary>
        <ChevronRight size={14} aria-hidden="true" />
        <b>{t('runDecision.lease.title')}</b>
        <span>{t('runDecision.lease.left', { count: lease.attemptsLeft, allowed: lease.attemptsAllowed })}</span>
      </summary>
      <div className="we-run-decision__lease-body">
        <span className="we-run-decision__lease-bars" aria-hidden="true">
          {Array.from({ length: lease.attemptsAllowed }, (_, index) => (
            <span key={index} data-used={index < lease.attemptsUsed || undefined} />
          ))}
        </span>
        <p>{t('runDecision.lease.used', { used: lease.attemptsUsed, allowed: lease.attemptsAllowed })}</p>
      </div>
    </details>
  )
}

type Watcher = { id: string; name: string; actor: Actor; reads: number }

/** Agent clients that only read the run, as the Timeline's watching lanes count them. */
function watchingAgents(activity: ReturnType<typeof useRunActivity>, userId: string | null, t: Translate): Watcher[] {
  const byAgent = new Map<string, Watcher | null>()
  for (const entry of activity) {
    const id = entry.actor.id
    if (entry.kind !== 'mcp_call' || entry.actor.kind !== 'agent' || !id || byAgent.get(id) === null) continue
    if (entry.write) {
      byAgent.set(id, null)
      continue
    }
    const actor = actorFromRunView(entry.actor, userId, t)
    const watcher = byAgent.get(id) ?? { id, name: actorName(actor, t), actor, reads: 0 }
    watcher.reads += 1
    byAgent.set(id, watcher)
  }
  return [...byAgent.values()].filter((watcher): watcher is Watcher => watcher !== null)
}
