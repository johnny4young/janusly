import { useEffect, useState } from 'react'
import { api, contractApi } from '../api'
import { useWorkflowStore } from '../store'
import { tApiError, useT } from '../i18n'
import { Button } from '@/components/ui/Button'
import { StatusSummary } from './ui/StatusSummary'
import { PLATFORM_TAG, useResourceRefresh, type ResourceTag } from '../lib/query-cache'
import { isGetWorkflowsLatestResponse } from '../lib/api-guards/operations/GetWorkflowsLatest'

const WATCHED_TAGS = [PLATFORM_TAG, 'workflows', 'upstream'] as const
const MUTATION_TAGS: readonly ResourceTag[] = ['workflows', 'upstream']

type OrgUpstreamSource = {
  id: string
  name: string
  enabled: boolean
  lastDegraded: boolean
}

export type WorkflowUpstreamSourcesCardProps = {
  workflowId?: string | undefined
  readOnly?: boolean
}

function parseSourceList(raw: unknown): string[] {
  if (!Array.isArray(raw)) return []
  return raw.filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
}

export function WorkflowUpstreamSourcesCard({
  workflowId: explicit,
  readOnly = false,
}: WorkflowUpstreamSourcesCardProps = {}) {
  const storeWorkflowId = useWorkflowStore((s) => s.currentWorkflowId)
  const storeWorkflowSaved = useWorkflowStore((s) => s.currentWorkflowSaved)
  const workflowId = explicit ?? (storeWorkflowSaved ? storeWorkflowId : undefined)
  // Keyed so one workflow's selection can never be saved over another's.
  return workflowId ? <SourcesCard key={workflowId} workflowId={workflowId} readOnly={readOnly} /> : null
}

function SourcesCard({ workflowId, readOnly }: { workflowId: string; readOnly: boolean }) {
  const { t } = useT()
  const addToast = useWorkflowStore((s) => s.addToast)
  const bumpPlatformVersion = useWorkflowStore((s) => s.bumpPlatformVersion)
  const [nonce, reload] = useResourceRefresh(WATCHED_TAGS)

  const [available, setAvailable] = useState<OrgUpstreamSource[]>([])
  const [saved, setSaved] = useState<string[] | null>(null)
  // Unsaved changes by name (true adds, false removes), applied over whatever `saved` a refetch brings.
  const [edits, setEdits] = useState<ReadonlyMap<string, boolean>>(new Map())
  const [failed, setFailed] = useState(false)
  const [saving, setSaving] = useState(false)

  useEffect(() => {
    let cancelled = false
    Promise.all([
      contractApi(
        'GET /workflows/latest',
        `/workflows/latest?workflowId=${encodeURIComponent(workflowId)}`,
        undefined,
        { guard: isGetWorkflowsLatestResponse },
      ),
      api('/upstream/sources'),
    ])
      .then(([latest, sourcesPayload]) => {
        if (cancelled) return
        const list = ((sourcesPayload as { sources?: OrgUpstreamSource[] } | null)?.sources) ?? []
        setAvailable(list)
        setSaved(parseSourceList(latest?.upstreamHealthSources))
        setFailed(false)
      })
      .catch(() => {
        if (!cancelled) setFailed(true)
      })
    return () => {
      cancelled = true
    }
  }, [workflowId, nonce])

  const initial = saved ?? []
  const added = [...edits].filter(([name, on]) => on && !initial.includes(name)).map(([name]) => name)
  const selected = [...initial.filter((name) => edits.get(name) !== false), ...added]

  const availableNames = new Set(available.map((s) => s.name))
  // Saved names stay listed while unticked, so the removal can be saved or undone.
  const staleNames = [...initial, ...added].filter((name) => !availableNames.has(name))
  const dirty = [...edits].some(([name, on]) => on !== initial.includes(name))

  function toggleSource(name: string): void {
    const on = !selected.includes(name)
    const next = new Map(edits)
    if (on === initial.includes(name)) next.delete(name)
    else next.set(name, on)
    setEdits(next)
  }

  async function onSave(): Promise<void> {
    setSaving(true)
    try {
      const resp = (await api(
        `/workflows/${encodeURIComponent(workflowId)}/upstream-sources`,
        {
          method: 'POST',
          body: JSON.stringify({ upstreamHealthSources: selected }),
        },
      )) as { upstreamHealthSources?: string[]; resumed?: boolean }
      setSaved(parseSourceList(resp?.upstreamHealthSources ?? selected))
      setEdits(new Map())
      addToast(
        resp?.resumed
          ? t('workflowUpstreamSources.savedResumed')
          : t('workflowUpstreamSources.saved'),
        'success',
      )
      bumpPlatformVersion(MUTATION_TAGS)
    } catch (err) {
      addToast(tApiError(err) || t('workflowUpstreamSources.error'), 'error')
    } finally {
      setSaving(false)
    }
  }

  return (
    <section
      className="we-card we-slo-panel"
      aria-labelledby="we-workflow-upstream-sources-title"
      data-testid="workflow-upstream-sources-card"
    >
      <h3 id="we-workflow-upstream-sources-title" className="section-title">
        {t('workflowUpstreamSources.title')}
      </h3>

      {saved === null ? (
        failed ? (
          <StatusSummary role="alert" tone="danger" title={t('workflowUpstreamSources.loadFailed')}
            actions={<Button size="sm" onClick={reload}>{t('common.retry')}</Button>} />
        ) : (
          <p className="helper-text" role="status">{t('common.loading')}</p>
        )
      ) : available.length === 0 && staleNames.length === 0 ? (
        <p className="helper-text" data-testid="workflow-upstream-sources-empty">
          {t('workflowUpstreamSources.empty')}
        </p>
      ) : (
        <div className="we-slo-panel__form">
          {available.map((source) => (
            <label key={source.id} className="we-checkbox-row">
              <input
                type="checkbox"
                checked={selected.includes(source.name)}
                disabled={readOnly || saving}
                onChange={() => toggleSource(source.name)}
              />
              <span>{source.name}</span>
              {source.lastDegraded && source.enabled && (
                <span className="we-pill" data-tone="danger">{t('upstreamHealth.status.degraded_performance')}</span>
              )}
              {!source.enabled && (
                <span className="we-pill" data-tone="neutral">{t('upstreamHealth.disabled')}</span>
              )}
            </label>
          ))}
          {staleNames.map((name) => (
            <label key={`stale-${name}`} className="we-checkbox-row">
              <input
                type="checkbox"
                checked={selected.includes(name)}
                disabled={readOnly || saving}
                onChange={() => toggleSource(name)}
              />
              <span>{name}</span>
              <span className="we-pill" data-tone="warning">{t('workflowUpstreamSources.missingSource')}</span>
            </label>
          ))}
          {!readOnly && (
            <div className="we-slo-panel__actions">
              <Button
                variant="primary"
                size="sm"
                type="button"
                disabled={saving || !dirty}
                onClick={() => void onSave()}
              >
                {t('common.save')}
              </Button>
            </div>
          )}
        </div>
      )}
    </section>
  )
}
