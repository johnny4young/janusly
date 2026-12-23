import { useEffect, useState } from 'react'
import { api, contractApi } from '../api'
import { useWorkflowStore } from '../store'
import { tApiError, useT } from '../i18n'
import { Button } from '@/components/ui/Button'
import { PLATFORM_TAG, useInvalidationNonce, type ResourceTag } from '../lib/query-cache'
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
  const { t } = useT()
  const addToast = useWorkflowStore((s) => s.addToast)
  const bumpPlatformVersion = useWorkflowStore((s) => s.bumpPlatformVersion)
  const invalidationNonce = useInvalidationNonce(WATCHED_TAGS)
  const storeWorkflowId = useWorkflowStore((s) => s.currentWorkflowId)
  const storeWorkflowSaved = useWorkflowStore((s) => s.currentWorkflowSaved)
  const workflowId = explicit ?? (storeWorkflowSaved ? storeWorkflowId : undefined)

  const [available, setAvailable] = useState<OrgUpstreamSource[]>([])
  const [selected, setSelected] = useState<string[]>([])
  const [initial, setInitial] = useState<string[]>([])
  const [loading, setLoading] = useState(false)
  const [saving, setSaving] = useState(false)

  useEffect(() => {
    if (!workflowId) return
    let cancelled = false
    setLoading(true)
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
        const current = parseSourceList(latest?.upstreamHealthSources)
        const list = ((sourcesPayload as { sources?: OrgUpstreamSource[] } | null)?.sources) ?? []
        setAvailable(list)
        setSelected(current)
        setInitial(current)
        setLoading(false)
      })
      .catch(() => {
        if (!cancelled) setLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [workflowId, invalidationNonce])

  if (!workflowId) return null

  const availableNames = new Set(available.map((s) => s.name))
  const staleNames = selected.filter((name) => !availableNames.has(name))
  const dirty =
    selected.length !== initial.length ||
    selected.some((name, index) => name !== initial[index])

  function toggleSource(name: string): void {
    setSelected((prev) =>
      prev.includes(name) ? prev.filter((item) => item !== name) : [...prev, name],
    )
  }

  async function onSave(): Promise<void> {
    if (!workflowId) return
    setSaving(true)
    try {
      const resp = (await api(
        `/workflows/${encodeURIComponent(workflowId)}/upstream-sources`,
        {
          method: 'POST',
          body: JSON.stringify({ upstreamHealthSources: selected }),
        },
      )) as { upstreamHealthSources?: string[]; resumed?: boolean }
      const saved = parseSourceList(resp?.upstreamHealthSources ?? selected)
      setSelected(saved)
      setInitial(saved)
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

      {loading ? (
        <p className="helper-text" role="status">{t('common.loading')}</p>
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
                checked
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
