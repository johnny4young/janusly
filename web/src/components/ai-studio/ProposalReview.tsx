import { useEffect, useRef, useState } from 'react'
import { ArrowRight, Check, Minus, Plus, TriangleAlert } from 'lucide-react'
import { getNodeLabel } from '../../constants'
import { Trans, useT } from '../../i18n'
import { JANUSLY_AI } from '../../lib/actors'
import type { WorkflowAuthorityChange, WorkflowProposalChanges } from '../../lib/api-types.generated'
import type { WorkflowProposalResponse } from '../../types'
import { ActorGlyph } from '../ui/ActorGlyph'
import { Button } from '../ui/Button'
import { FormDisclosure } from '../ui/Form'
import { StatusSummary } from '../ui/StatusSummary'
import { ExperienceNameField } from './ExperienceNameField'
import { ExperienceReview } from './ExperienceReview'
import {
  MAX_PROPOSAL_INPUT_DEFAULTS,
  SIGNAL_COPY_KEYS,
  describeAiError,
  formatWorkflowInputDefault,
} from './model'
import { proposalChangeCount } from '../proposal-preview'
import type { AiStudioModel } from './useAiStudioController'
import './ProposalReview.css'

type AuthorityRow = WorkflowAuthorityChange['rows'][number]
type ChangeEntry = WorkflowProposalChanges['entries'][number]
type Translate = ReturnType<typeof useT>['t']

const REVIEW_STEP = 3
const STEP_COUNT = 4
const IDENTITIES_SHOWN = 3
const VERSION_SHOWN = 12

const shortVersion = (version: string) => version.length > VERSION_SHOWN ? `${version.slice(0, VERSION_SHOWN)}…` : version

/** Each step's name; a removed step is named from its change entry. */
function proposalStepNames({ changes, workflow }: WorkflowProposalResponse['proposal']): Map<string, string> {
  return new Map([
    ...changes.entries.map(entry => [entry.nodeId, entry.label || getNodeLabel(entry.nodeType)] as const),
    ...workflow.nodes.map(node => [node.id, node.label?.trim() || getNodeLabel(node.type)] as const),
  ])
}

/** What one authority row means, in a sentence: tools and credentials by id, steps by name. */
function AuthorityEffect({ row, names, agents }: { row: AuthorityRow; names: ReadonlyMap<string, string>; agents: string[] }) {
  const { t } = useT()
  const byStep = row.kind === 'approvals' || row.kind === 'agent_writes'
  // The server caps each identity list, so counts come from the exact before and after.
  const list = (ids: string[], total = ids.length) => {
    const shown = ids.slice(0, IDENTITIES_SHOWN).map(id => byStep ? names.get(id) ?? id : id).join(', ')
    return total > IDENTITIES_SHOWN ? `${shown} ${t('aiStudio.review.authority.more', { count: total - IDENTITIES_SHOWN })}` : shown
  }
  // With no agent able to write, the read-only agents are named.
  const reason = row.kind === 'agent_writes' && row.reason === 'none' && agents.length > 0 ? 'readOnly' : row.reason
  const ids = reason === 'readOnly' ? agents : reason === 'unchanged' ? row.kept : reason === 'removed' ? row.removed : row.added
  const total = reason === 'unchanged' ? row.after
    : reason === 'added' ? row.after - row.before
      : reason === 'removed' ? row.before - row.after
        : ids.length
  return (
    <Trans
      i18nKey={`aiStudio.review.authority.effect.${row.kind}.${reason}`}
      values={{ count: total, ids: list(ids, total), added: list(row.added), removed: list(row.removed) }}
      components={{ b: <strong />, code: <code /> }}
    />
  )
}

function AuthorityTable({ proposal }: { proposal: WorkflowProposalResponse['proposal'] }) {
  const { t } = useT()
  const { authorityChange: { rows }, workflow } = proposal
  const names = proposalStepNames(proposal)
  const agents = workflow.nodes.filter(node => node.type === 'agent' || node.type === 'multi_agent').map(node => node.id)
  return (
    <section className="proposal-review__section" aria-labelledby="proposal-authority-heading">
      <h3 id="proposal-authority-heading">
        {t('aiStudio.review.authority.heading')}
        <span>{t('aiStudio.review.authority.legend')}</span>
      </h3>
      <dl className="proposal-authority" data-testid="proposal-authority">
        {rows.map(row => (
          <div key={row.kind} className="proposal-authority__row" data-testid={`proposal-authority-${row.kind}`}>
            <dt>{t(`aiStudio.review.authority.kind.${row.kind}`)}</dt>
            <dd
              className="proposal-authority__count"
              data-changed={row.before !== row.after || undefined}
              aria-label={t('aiStudio.review.authority.countAria', { before: row.before, after: row.after })}
            >
              <span aria-hidden="true">{row.before}</span>
              <ArrowRight size={12} aria-hidden="true" />
              <span aria-hidden="true">{row.after}</span>
            </dd>
            <dd className="proposal-authority__effect"><AuthorityEffect row={row} names={names} agents={agents} /></dd>
          </div>
        ))}
      </dl>
    </section>
  )
}

function describeChange(entry: ChangeEntry, names: Map<string, string>, after: Set<string>, t: Translate): string {
  const upstream = entry.upstream.map(id => names.get(id) ?? id).join(', ')
  const type = getNodeLabel(entry.nodeType)
  // An unnamed step is already called by its type, so the sentence does not repeat it.
  const named = names.get(entry.nodeId) !== type
  switch (entry.kind) {
    case 'step_added':
      if (!upstream) return named ? t('aiStudio.review.changes.addedAlone', { type }) : t('aiStudio.review.changes.addedNew')
      return named ? t('aiStudio.review.changes.added', { type, upstream }) : t('aiStudio.review.changes.addedAfter', { upstream })
    case 'approval_added':
      if (entry.fields.length > 0) return t('aiStudio.review.changes.becomesApproval')
      return upstream ? t('aiStudio.review.changes.approvalAdded', { upstream }) : t('aiStudio.review.changes.approvalAddedAlone')
    case 'approval_removed':
      return after.has(entry.nodeId) ? t('aiStudio.review.changes.stopsApproval') : t('aiStudio.review.changes.approvalRemoved')
    case 'step_removed':
      return t('aiStudio.review.changes.removed')
    default:
      return t(entry.fieldsTruncated ? 'aiStudio.review.changes.changedAtLeast' : 'aiStudio.review.changes.changed', { count: entry.fields.length })
  }
}

function changeMark(entry: ChangeEntry, after: Set<string>) {
  if (entry.kind === 'step_removed' || (entry.kind === 'approval_removed' && !after.has(entry.nodeId))) return 'removed'
  return entry.fields.length > 0 ? 'changed' : 'added'
}

const MARK_ICON = {
  added: <Plus size={12} aria-hidden="true" />,
  changed: <span aria-hidden="true">~</span>,
  removed: <Minus size={12} aria-hidden="true" />,
}

// An opened diff scrolls into the rail's view, clear of the pinned actions below it.
function revealDiff(node: HTMLPreElement | null) {
  if (!node) return
  const actions = node.closest('.proposal-rail')?.querySelector<HTMLElement>('.proposal-review__footer')
  node.style.scrollMarginBottom = `${actions?.offsetHeight ?? 0}px`
  node.scrollIntoView?.({ block: 'nearest' })
}

function ChangeList({ proposal }: { proposal: WorkflowProposalResponse }) {
  const { t } = useT()
  const [open, setOpen] = useState<ReadonlySet<string>>(() => new Set())
  const { changes, workflow } = proposal.proposal
  const count = proposalChangeCount(proposal)
  const after = new Set(workflow.nodes.map(node => node.id))
  const names = proposalStepNames(proposal.proposal)
  const toggle = (nodeId: string) => setOpen(current => {
    const next = new Set(current)
    if (!next.delete(nodeId)) next.add(nodeId)
    return next
  })
  return (
    <section className="proposal-review__section" aria-labelledby="proposal-changes-heading">
      <h3 id="proposal-changes-heading">
        {count === 0 ? t('aiStudio.review.changes.none') : t('aiStudio.review.changes.heading', { count })}
      </h3>
      <ul className="proposal-changes" data-testid="proposal-changes">
        {changes.entries.map((entry) => {
          const mark = changeMark(entry, after)
          const label = names.get(entry.nodeId) ?? entry.nodeId
          const expanded = open.has(entry.nodeId)
          const diffId = `proposal-diff-${entry.nodeId}`
          return (
            <li key={`${entry.kind}:${entry.nodeId}`} data-testid={`proposal-change-${entry.nodeId}`}>
              <div className="proposal-change">
                <span className="proposal-change__mark" data-mark={mark} role="img" aria-label={t(`aiStudio.review.changes.mark.${mark}`)}>
                  {MARK_ICON[mark]}
                </span>
                <p><strong>{label}</strong> {describeChange(entry, names, after, t)}</p>
                {entry.fields.length > 0 && (
                  <Button
                    size="sm"
                    aria-expanded={expanded}
                    aria-controls={diffId}
                    aria-label={t(expanded ? 'aiStudio.review.changes.hideAria' : 'aiStudio.review.changes.showAria', { label })}
                    onClick={() => toggle(entry.nodeId)}
                  >
                    {t(expanded ? 'aiStudio.review.changes.hide' : 'aiStudio.review.changes.show')}
                  </Button>
                )}
              </div>
              {expanded && (
                <>
                  <pre className="proposal-diff" id={diffId} data-testid={diffId} ref={revealDiff}>
                    {entry.fields.map(field => (
                      <span key={field.path}>
                        {field.before !== '' && <span data-side="before">{`- "${field.path}": ${field.before}\n`}</span>}
                        {field.after !== '' && <span data-side="after">{`+ "${field.path}": ${field.after}\n`}</span>}
                      </span>
                    ))}
                  </pre>
                  {entry.fieldsTruncated && <p className="proposal-review__note">{t('aiStudio.review.changes.fieldsTruncated')}</p>}
                </>
              )}
            </li>
          )
        })}
      </ul>
      {changes.truncated && (
        <p className="proposal-review__note">{t('aiStudio.review.changes.truncated', { count: changes.entries.length })}</p>
      )}
      {open.size > 0 && <p className="proposal-review__note">{t('aiStudio.review.changes.masked')}</p>}
    </section>
  )
}

// The review step: what was asked, what authority changes, each change, and
// one all-or-nothing Apply. Save and Run stay in the builder.
export function ProposalReview({ model }: { model: AiStudioModel }) {
  const { t } = useT()
  const {
    proposal,
    briefCompilation,
    catalog,
    proposalCatalogCurrent,
    proposalApplicable,
    experienceAvailable,
    authoringError,
  } = model
  const titleRef = useRef<HTMLHeadingElement | null>(null)
  // The control that built the proposal is gone; start reading from the title.
  useEffect(() => { titleRef.current?.focus() }, [])
  if (!proposal) return null
  const { readiness } = proposal.proposal
  const generatedProposal = !proposal.experienceDecision || proposal.experienceDecision.mode === 'GENERATE'
  const blocking = readiness.issues.filter(issue => issue.severity === 'fail').length + proposal.bindings.missing.length
  const checkPassed = blocking === 0 && proposalApplicable
  const warnings = readiness.issues.filter(issue => issue.severity === 'warn').length + (catalog?.warnings.length ?? 0)
  const inputDefaults = Object.entries(proposal.proposal.workflow.inputs?.properties ?? {})
    .filter(([, schema]) => Object.prototype.hasOwnProperty.call(schema, 'default'))
  const signals = [...proposal.proposal.assumptions, ...proposal.proposal.risks]
  return (
    <section className="proposal-review" data-testid="workflow-proposal" aria-labelledby="proposal-review-title">
      <header className="proposal-review__header">
        <ActorGlyph actor={JANUSLY_AI} size="lg" />
        <h2 id="proposal-review-title" ref={titleRef} tabIndex={-1}>{t('aiStudio.review.title')}</h2>
      </header>
      <div className="proposal-review__progress" aria-hidden="true">
        {Array.from({ length: STEP_COUNT }, (_, index) => (
          <span key={index} data-state={index + 1 < REVIEW_STEP ? 'done' : index + 1 === REVIEW_STEP ? 'current' : 'todo'} />
        ))}
      </div>
      <p className="proposal-review__step">
        {t('aiStudio.review.step', { current: REVIEW_STEP, total: STEP_COUNT })}
        {' · '}
        <strong>{t('aiStudio.review.stepName')}</strong>
        {t('aiStudio.review.stepThen')}
      </p>

      {briefCompilation && (
        <figure className="proposal-review__request" data-testid="proposal-review-request">
          <figcaption>{t('aiStudio.review.asked')}</figcaption>
          <blockquote>{briefCompilation.sourcePrompt}</blockquote>
        </figure>
      )}

      {proposal.experienceDecision && <ExperienceReview decision={proposal.experienceDecision} />}
      {experienceAvailable && <ExperienceNameField model={model} />}
      {proposal.providerGuarded ? (
        <div data-testid="provider-output-guarded">
          <StatusSummary role="status" tone="warning" title={t('aiStudio.proposal.guardedTitle')} description={t('aiStudio.proposal.guardedBody')} />
        </div>
      ) : proposal.mode === 'fallback' && generatedProposal && (
        <StatusSummary role="status" tone="info" title={t('aiStudio.proposal.localTitle')} description={t('aiStudio.proposal.localBody')} />
      )}
      {proposal.aiError && (
        <StatusSummary role="status" tone="warning" title={t('aiStudio.aiFailedTitle')} description={describeAiError(t, proposal.aiError)} />
      )}
      {proposal.bonBackoff && (
        <div data-testid="ai-candidate-backoff">
          <StatusSummary role="status" tone="warning" title={t('aiStudio.backoff.title')} description={t('aiStudio.backoff.body', proposal.bonBackoff)} />
        </div>
      )}

      {proposal.proposal.authorityChange.rows.length > 0 && <AuthorityTable proposal={proposal.proposal} />}
      <ChangeList proposal={proposal} />

      {!proposal.bindings.complete && (
        <div className="ai-binding-report" data-testid="capability-binding-report">
          <StatusSummary
            tone="warning"
            title={t('aiStudio.binding.incomplete')}
            description={t('aiStudio.binding.summary', {
              resolved: proposal.bindings.resolved.length,
              missing: proposal.bindings.missing.length,
            })}
          />
          {proposal.bindings.missing.map((binding, index) => (
            <article className="ai-binding-missing" key={[binding.nodeId, binding.field, index].join('-')}>
              <strong>{t('aiStudio.binding.missingAt', { node: binding.nodeId || t('common.unknown'), field: binding.field })}</strong>
              <span>{binding.requested ?? binding.reason ?? t('common.unknown')}</span>
              {binding.alternatives.length > 0 && (
                <small>{t('aiStudio.binding.alternatives', { alternatives: binding.alternatives.join(', ') })}</small>
              )}
            </article>
          ))}
          <small>{t('aiStudio.brief.questions')}</small>
          {proposal.bindings.resolved.length > 0 && (
            <FormDisclosure summary={t('aiStudio.binding.resolved')}>
              <ul>
                {proposal.bindings.resolved.map((binding, index) => (
                  <li key={[binding.nodeId, binding.field, index].join('-')}>
                    <strong>{binding.nodeId}</strong>
                    <span>{binding.resolvedId ?? binding.requested}</span>
                  </li>
                ))}
              </ul>
            </FormDisclosure>
          )}
        </div>
      )}

      <div className="ai-assurance-summary" data-testid="workflow-assurance-summary">
        <span className="helper-text">{t('aiStudio.assurance.heading')}</span>
        {proposal.proposal.qualification.intent && <span className="mode-pill mode-pill-ai">{t('aiStudio.assurance.intent')}</span>}
        {proposal.proposal.qualification.recovery && <span className="mode-pill mode-pill-ai">{t('aiStudio.assurance.recovery')}</span>}
        {proposal.proposal.qualification.semantic && <span className="mode-pill mode-pill-ai">{t('aiStudio.assurance.qualification')}</span>}
      </div>

      {readiness.issues.length > 0 && (
        <FormDisclosure summary={t('aiStudio.proposal.readinessIssues')}>
          <ul className="ai-proposal-issues">
            {readiness.issues.map((issue, index) => (
              <li key={[issue.code, index].join('-')}>
                <strong>{issue.code}</strong>
                <span>{issue.message}</span>
                {issue.suggestion && <small>{issue.suggestion}</small>}
              </li>
            ))}
          </ul>
        </FormDisclosure>
      )}
      {signals.length > 0 && (
        <FormDisclosure summary={t('aiStudio.proposal.assumptionsRisks')}>
          <ul className="ai-proposal-signals">
            {signals.map(signal => <li key={signal}>{t(SIGNAL_COPY_KEYS[signal] ?? 'aiStudio.proposal.signal.other', { signal })}</li>)}
          </ul>
        </FormDisclosure>
      )}
      {inputDefaults.length > 0 && (
        <FormDisclosure className="ai-proposal-inputs" summary={`${t('aiStudio.brief.inputs')} (${inputDefaults.length})`}>
          <dl className="ai-proposal-facts">
            {inputDefaults.slice(0, MAX_PROPOSAL_INPUT_DEFAULTS).map(([name, schema]) => (
              <div key={name}>
                <dt>{name}</dt>
                <dd>{formatWorkflowInputDefault(schema.default)}</dd>
                {schema.description && <small>{schema.description}</small>}
              </div>
            ))}
          </dl>
          {inputDefaults.length > MAX_PROPOSAL_INPUT_DEFAULTS && (
            <small>{t('dlq.bulkErrorsMore', { count: inputDefaults.length - MAX_PROPOSAL_INPUT_DEFAULTS })}</small>
          )}
        </FormDisclosure>
      )}

      {!proposalCatalogCurrent ? (
        <StatusSummary role="status" tone="warning" title={t('aiStudio.apply.blocked')} description={t('aiStudio.brief.questions')} />
      ) : !proposalApplicable && (
        <StatusSummary role="status" tone="warning" title={t('aiStudio.apply.blocked')} description={t('aiStudio.apply.blockedBody')} />
      )}
      {authoringError && (
        <StatusSummary role="alert" tone="danger" title={t('aiStudio.authoring.failed')} description={authoringError} />
      )}

      <p className="proposal-review__check" data-testid="proposal-catalog-check" title={proposal.bindings.catalogVersion} data-tone={checkPassed ? 'success' : 'warning'}>
        {checkPassed ? <Check size={14} aria-hidden="true" /> : <TriangleAlert size={14} aria-hidden="true" />}
        <strong>{t('aiStudio.review.check.title')}</strong>
        <span>
          {' · '}
          {[
            t('aiStudio.review.check.catalog', { version: shortVersion(proposal.bindings.catalogVersion) }),
            t('aiStudio.review.check.blocking', { count: blocking }),
            t('aiStudio.review.check.warnings', { count: warnings }),
          ].join(' · ')}
        </span>
      </p>
    </section>
  )
}

/** Apply, revise or discard, pinned to the foot of the rail while the review scrolls above it. */
export function ProposalReviewActions({ model }: { model: AiStudioModel }) {
  const { t } = useT()
  const { proposalApplicable, authoringLoading, applyProposal, reviseProposal, discardProposal } = model
  const busy = authoringLoading === 'apply'
  return (
    <footer className="proposal-review__footer" role="group" aria-labelledby="proposal-review-title" data-testid="proposal-review-actions">
      <div className="proposal-review__actions">
        <Button
          variant="primary"
          size="lg"
          loading={busy}
          loadingLabel={t('aiStudio.apply.applying')}
          disabled={!proposalApplicable}
          onClick={() => { void applyProposal() }}
        >
          {t('aiStudio.apply.action')}
        </Button>
        <Button size="lg" disabled={busy} onClick={reviseProposal}>{t('aiStudio.review.revise')}</Button>
        <Button variant="ghost" size="lg" className="proposal-review__discard" disabled={busy} onClick={discardProposal}>
          {t('aiStudio.review.discard')}
        </Button>
      </div>
      <p className="proposal-review__note">{t('aiStudio.review.note')}</p>
    </footer>
  )
}
