/** The Builder's top bar: where the workflow sits, what the canvas holds, and its actions. */

import { useEffect, useRef, useState, type ReactNode } from 'react'
import { ChevronRight, Loader2, MoreHorizontal, Sparkles } from 'lucide-react'

import { useT } from '../i18n'
import { startDraftTest } from '../lib/draft-test'
import { useWorkflowStore } from '../store'
import type { ActiveTab, AiHealth, ReadinessResult } from '../types'
import { BrandMark } from './BrandMark'
import { openAuthoringProblemsList } from './open-authoring-problem'
import { proposalChangeCount, useProposalPreview } from './proposal-preview'
import { UserMenu, type OperatorStatus } from './UserMenu'
import { WorkflowHealthBadge } from './WorkflowHealthBadge'
import { ReadinessSummary, useWorkflowReadiness, type WorkflowReadiness } from './WorkflowReadinessBadge'

type Action = 'validate' | 'test' | 'save' | 'run'

export type BuilderTopBarProps = {
  activeTab: ActiveTab
  permissions: readonly string[]
  workflowName: string
  workflowId: string
  workflowSaved: boolean
  workflowVersion: number | null
  environment: 'sandbox' | 'production'
  aiHealth: AiHealth | null
  docsUrl: string | null
  operator: OperatorStatus
  onWorkflowNameChange: (name: string) => void
  onValidate: () => unknown
  onSave: () => unknown
  onStart: () => unknown
  onOpenTab: (tab: ActiveTab) => void
  onOpenHelp: () => void
  onReadinessResult: (result: ReadinessResult | null) => void
}

/** The version Save makes: one past the newest saved version this canvas knows of. */
export function nextVersion(saved: boolean, onCanvas: number | null, newest: number | null): number {
  return saved ? Math.max(onCanvas ?? 0, newest ?? 0) + 1 : 1
}

export function BuilderTopBar(props: BuilderTopBarProps) {
  const { t } = useT()
  const { permissions, workflowVersion, workflowSaved } = props
  const canWrite = permissions.includes('workflows.write')
  const canStart = permissions.includes('runs.start')
  // Readiness runs where it always did: the inspector, for someone who can fix what it finds.
  const checksReadiness = props.activeTab === 'inspector' && canWrite
  const dirty = useWorkflowStore((state) => state.workflowDirty)
  const proposal = useProposalPreview((state) => state.proposal)
  const proposed = proposal ? proposalChangeCount(proposal) : 0
  const newest = useWorkflowStore((state) => (state.newestSavedVersion?.workflowId === props.workflowId ? state.newestSavedVersion.version : null))
  const readiness = useWorkflowReadiness(checksReadiness, props.onReadinessResult)
  const [busy, setBusy] = useState<Action | null>(null)
  const busyRef = useRef<Action | null>(null)

  const run = async (kind: Action, action: () => unknown) => {
    if (busyRef.current) return
    busyRef.current = kind
    setBusy(kind)
    try {
      await action()
    } finally {
      busyRef.current = null
      setBusy(null)
    }
  }

  const action = (kind: Action, onAction: () => unknown, allowed: boolean, children: ReactNode) => (
    <button
      type="button"
      className="builder-action"
      onClick={() => { void run(kind, onAction) }}
      disabled={busy !== null || !allowed}
      aria-busy={busy === kind}
      data-testid={`builder-${kind === 'test' ? 'test-draft' : kind}`}
    >
      {busy === kind && <Loader2 size={13} className="we-spin" aria-hidden="true" />}
      {children}
    </button>
  )

  const state = proposed > 0 ? 'proposal' : dirty || workflowVersion === null ? 'draft' : 'saved'
  const base = workflowVersion === null
    ? t('topbar.builder.draftNew')
    : t(state === 'saved' ? 'topbar.builder.saved' : 'topbar.builder.draft', { version: workflowVersion })

  return (
    <>
      <div className="top-bar-left">
        <BrandMark size={30} />
        <nav className="top-bar-breadcrumb" aria-label={t('layout.workflowStatus')}>
          <button
            type="button"
            className="ui-text-button top-bar-breadcrumb__link"
            onClick={() => props.onOpenTab('workflows')}
            data-testid="builder-breadcrumb-workflows"
          >
            {t('workspace.destination.workflows.label')}
          </button>
          <ChevronRight size={12} aria-hidden="true" />
          <input
            className="top-bar-workflow-name"
            value={props.workflowName}
            onChange={(event) => props.onWorkflowNameChange(event.target.value)}
            aria-label={t('sidebar.field.name')}
            disabled={!canWrite}
            data-testid="top-bar-workflow-name"
          />
        </nav>
        <span className="builder-chip" data-state={state} data-testid="builder-chip">
          {proposed > 0 ? t('topbar.builder.proposed', { base, count: proposed }) : base}
        </span>
      </div>
      <div className="top-bar-right builder-actions">
        {action('validate', props.onValidate, canWrite, t('topbar.builder.validate'))}
        {action('test', startDraftTest, canWrite && canStart, (
          <>
            {t('topbar.builder.testDraft')}
            <span className="builder-action__note">{t('topbar.builder.testDraftNote')}</span>
          </>
        ))}
        {action('save', props.onSave, canWrite, t('topbar.builder.saveAs', { version: nextVersion(workflowSaved, workflowVersion, newest) }))}
        {action('run', props.onStart, canStart, busy === 'run' ? t('topbar.builder.running') : t('topbar.builder.run'))}
        <BuilderDetails
          permissions={permissions}
          workflowId={props.workflowId}
          workflowSaved={workflowSaved}
          environment={props.environment}
          aiHealth={props.aiHealth}
          readiness={checksReadiness ? readiness : null}
          onOpenTab={props.onOpenTab}
        />
        <UserMenu compact aiHealth={props.aiHealth} docsUrl={props.docsUrl} operator={props.operator} onOpenTab={props.onOpenTab} onOpenShortcuts={props.onOpenHelp} />
      </div>
    </>
  )
}

/** Facts about the workflow that the bar does not spell out: readiness, score, mode and AI. */
function BuilderDetails({ permissions, workflowId, workflowSaved, environment, aiHealth, readiness, onOpenTab }: {
  permissions: readonly string[]
  workflowId: string
  workflowSaved: boolean
  environment: 'sandbox' | 'production'
  aiHealth: AiHealth | null
  /** Null where the readiness check does not run. */
  readiness: WorkflowReadiness | null
  onOpenTab: (tab: ActiveTab) => void
}) {
  const { t } = useT()
  const [open, setOpen] = useState(false)
  const rootRef = useRef<HTMLDivElement>(null)
  const triggerRef = useRef<HTMLButtonElement>(null)

  useEffect(() => {
    if (!open) return
    const onPointer = (event: MouseEvent) => {
      if (!rootRef.current?.contains(event.target as Node)) setOpen(false)
    }
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return
      event.preventDefault()
      setOpen(false)
      triggerRef.current?.focus()
    }
    document.addEventListener('mousedown', onPointer)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('mousedown', onPointer)
      document.removeEventListener('keydown', onKey)
    }
  }, [open])

  const close = (then: () => void) => () => { setOpen(false); then() }
  const aiLive = aiHealth?.enabled === true
  const aiLabel = (
    <>
      <Sparkles size={12} aria-hidden="true" />
      {aiLive ? t('sidebar.aiMode.connected') : t('sidebar.aiMode.localMode')}
    </>
  )

  return (
    <div className="builder-details" ref={rootRef}>
      <button
        ref={triggerRef}
        type="button"
        className="builder-action builder-action--icon"
        aria-expanded={open}
        aria-haspopup="dialog"
        aria-label={t('topbar.builder.details')}
        title={t('topbar.builder.details')}
        onClick={() => setOpen((value) => !value)}
        data-testid="builder-details"
      >
        <MoreHorizontal size={16} aria-hidden="true" />
      </button>
      {open && (
        <div className="builder-details__popover" role="dialog" aria-label={t('topbar.builder.details')} data-surface="page" data-testid="builder-details-popover">
          {readiness && (
            <div className="builder-details__row">
              <span>{t('topbar.builder.readiness')}</span>
              <ReadinessSummary readiness={readiness} onOpenProblems={close(openAuthoringProblemsList)} />
            </div>
          )}
          {permissions.includes('workflows.read') && workflowSaved && (
            <div className="builder-details__row builder-details__row--stack">
              <span>{t('topbar.builder.score')}</span>
              <WorkflowHealthBadge workflowId={workflowId} />
            </div>
          )}
          <div className="builder-details__row">
            <span>{t('topbar.builder.mode')}</span>
            <span className={`top-bar-env top-bar-env--${environment}`} data-testid="builder-details-mode">
              {t(environment === 'production' ? 'topbar.env.production' : 'topbar.env.sandbox')}
            </span>
          </div>
          <div className="builder-details__row">
            <span>{t('topbar.builder.ai')}</span>
            {permissions.includes('ai.write') ? (
              <button
                type="button"
                className="builder-details__ai"
                data-live={aiLive}
                onClick={close(() => onOpenTab('ai-studio'))}
                title={aiLive ? t('sidebar.aiMode.liveHint') : t('sidebar.aiMode.localHint')}
                data-testid="builder-details-ai"
              >
                {aiLabel}
              </button>
            ) : <span className="builder-details__ai" data-live={aiLive}>{aiLabel}</span>}
          </div>
        </div>
      )}
    </div>
  )
}
