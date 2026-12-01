/**
 * Badge that surfaces the deterministic production-readiness check from
 * the API (`POST /workflows/readiness`). Three visual states:
 *
 *   - green dot + "Production · Ready" — `status: "pass"`, no findings.
 *   - amber dot + "Production · {N} warning(s)" — `status: "warn"`, only informational
 *     issues (missing outputs, missing eval coverage placeholder, etc.).
 *   - red dot + "Production · {N} blocker(s)" — `status: "fail"`, at least one
 *     fail-level issue (no retry on external call, hardcoded secret).
 *
 * The summary opens the canonical authoring Problems scope. That surface owns
 * deduplication, localization, and deep links; the header never exposes a
 * second technical issue list.
 *
 * Refetches on semantic workflow revisions and the platform-version tick (the
 * cross-panel reactivity hook bumped on save / run / DLQ replay). Semantic
 * edits are debounced; canvas-only position changes do not trigger a request.
 *
 * The Builder top bar runs the check and shows its summary under Workflow
 * details; the canvas and Problems read the result it reports.
 */

import { useEffect, useState } from 'react'
import { ShieldCheck, AlertTriangle, ShieldAlert } from 'lucide-react'
import { api } from '../api'
import { useWorkflowStore } from '../store'
import { useT } from '../i18n'
import type { ReadinessResult } from '../types'
import { PLATFORM_TAG, useInvalidationNonce } from '../lib/query-cache'

const WORKFLOW_READINESS_TAGS = [PLATFORM_TAG, 'workflows', 'credentials', 'mcp'] as const

export type WorkflowReadiness = {
  result: ReadinessResult | null
  loading: boolean
  error: boolean
}

/** Runs the readiness check while `enabled` and reports each result, null while stale. */
export function useWorkflowReadiness(
  enabled: boolean,
  onResult?: (result: ReadinessResult | null) => void,
): WorkflowReadiness {
  // Select the canvas-to-JSON helper directly off the store: it is a stable
  // reference, so the effect only refires for a platform tick or a semantic
  // workflow revision, never for a node drag or a polling tick.
  const getWorkflowJson = useWorkflowStore((state) => state.getWorkflowJson)
  const platformVersion = useInvalidationNonce(WORKFLOW_READINESS_TAGS)
  const workflowRevision = useWorkflowStore((state) => state.workflowRevision)
  const [state, setState] = useState<WorkflowReadiness>({ result: null, loading: false, error: false })

  useEffect(() => {
    if (!enabled) return
    let cancelled = false
    setState({ result: null, loading: true, error: false })
    onResult?.(null)
    // Semantic edits can arrive on every keystroke. Debounce the deterministic
    // API check while still clearing stale findings immediately.
    const timer = window.setTimeout(() => {
      api('/workflows/readiness', { method: 'POST', body: JSON.stringify({ workflow: getWorkflowJson() }) })
        .then((payload) => {
          if (cancelled) return
          const next = payload as ReadinessResult
          setState({ result: next, loading: false, error: false })
          onResult?.(next)
        })
        .catch(() => {
          if (cancelled) return
          setState({ result: null, loading: false, error: true })
          onResult?.(null)
        })
    }, 180)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [enabled, getWorkflowJson, onResult, platformVersion, workflowRevision])

  return state
}

/** The readiness summary; it opens the canonical authoring Problems scope. */
export function ReadinessSummary({ readiness, onOpenProblems }: {
  readiness: WorkflowReadiness
  onOpenProblems: () => void
}) {
  const { t } = useT()
  const { result, loading, error } = readiness
  if (error) {
    return <span className="we-readiness-badge we-readiness-badge--error">{t('badges.readiness.unavailable')}</span>
  }
  if (loading || !result) {
    return (
      <span className="we-readiness-badge we-readiness-badge--loading" aria-live="polite">
        <span className="we-readiness-dot we-readiness-dot--idle" /> {t('badges.readiness.checking')}
      </span>
    )
  }

  const { status, issues } = result
  const failCount = issues.filter((issue) => issue.severity === 'fail').length
  const warnCount = issues.filter((issue) => issue.severity === 'warn').length

  const summaryLabel = status === 'pass'
    ? t('badges.readiness.productionReady')
    : status === 'warn'
      ? t('badges.readiness.warnings', { count: warnCount })
      : t('badges.readiness.blockers', { count: failCount })
  const Icon = status === 'pass' ? ShieldCheck : status === 'warn' ? AlertTriangle : ShieldAlert

  return (
    <div className={`we-readiness-badge we-readiness-badge--${status}`}>
      <button
        type="button"
        className="we-readiness-badge__summary"
        onClick={onOpenProblems}
        aria-label={t('badges.readiness.aria', { summary: summaryLabel })}
        data-testid="workflow-readiness-summary"
      >
        <Icon size={14} aria-hidden="true" />
        <span>{summaryLabel}</span>
      </button>
    </div>
  )
}
