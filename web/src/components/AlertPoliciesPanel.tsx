/**
 * Alert policies admin CRUD inside `OperationsPage`. v1 surfaces the
 * core flows: list, create, toggle enabled, delete. The form swaps its
 * parameters sub-form based on the selected trigger. Triggers and
 * destinations the server no longer accepts show only on saved policies.
 *
 * The server's `permission: "alerts.write"` is the load-bearing gate.
 * Non-admin operators see the form but writes return 403; the toast
 * envelope is translated via `tApiError`.
 */

import React, { useEffect, useMemo, useState } from 'react'
import { LoadingSkeleton } from './LoadingSkeleton'
import { AlertCircle, Bell, BellOff, Pencil, Plus, Trash2, ToggleLeft, ToggleRight } from 'lucide-react'
import { EmptyState } from './EmptyState'
import {
  ALERT_COOLDOWN_SECONDS_DEFAULT,
  ALERT_DESTINATIONS,
  ALERT_TRIGGERS,
} from '@/lib/alert-policy-values'
import { api } from '../api'
import { useWorkflowStore } from '../store'
import { tApiError, useT } from '../i18n'
import { useConfirm } from './ConfirmDialog'
import { Button } from '@/components/ui/Button'
import { SwitchField } from '@/components/ui/SwitchField'
import type { Credential as CredentialRecord } from '../types'
import { PLATFORM_TAG, useInvalidationNonce } from '@/lib/query-cache'
import './AlertPoliciesPanel.css'

const ALERT_POLICY_MUTATION_TAGS = ['alert-policies'] as const

type Channel = {
  type?: string
  destination?: string
  credentialName?: string
  params?: Record<string, unknown>
}

type AlertPolicy = {
  id: string
  name: string
  trigger: string
  parameters: Record<string, unknown>
  channels: Channel[]
  cooldownSeconds: number
  enabled: boolean
  supported?: boolean
}

type Credential = Pick<CredentialRecord, 'id' | 'name' | 'kind'>

type SlackInteractionConnection = {
  id: string
  name: string
  enabled: boolean
}

/**
 * Form-only channel: the persisted `Channel` plus a stable client key. A list
 * keyed by array index corrupts controlled-input state when a middle row is
 * removed (the indices shift, so React reuses the wrong row's inputs); `_key`
 * stays attached to its row so removal reconciles correctly. Stripped before save.
 */
type FormChannel = {
  destination: string
  credentialName: string
  params: Record<string, unknown>
  _key: string
}
const newChannelKey = (): string => crypto.randomUUID()

// The dispatcher reads `type` and, for Slack, `params.credential`; the form keeps
// the credential only in `credentialName` and mirrors it on save.
function normalizeChannel(channel: Channel): FormChannel {
  const destination = channel.type ?? channel.destination ?? 'slack'
  const params = { ...channel.params }
  const credentialName =
    destination === 'slack' && typeof params.credential === 'string'
      ? params.credential
      : channel.credentialName ?? ''
  return { destination, credentialName, params, _key: newChannelKey() }
}

function serializeChannel({ destination, credentialName, params }: FormChannel): Record<string, unknown> {
  const name = credentialName.trim()
  const nextParams = { ...params }
  if (destination === 'slack') {
    if (name) nextParams.credential = name
    else delete nextParams.credential
  }
  return { type: destination, destination, ...(name ? { credentialName: name } : {}), params: nextParams }
}

const isListed = (list: readonly string[], value: string): boolean => list.includes(value)

// A row still to be filled in is left out; a destination the form cannot edit
// is sent, so the server refuses it instead of the save dropping it.
function isFilled({ destination, credentialName, params }: FormChannel): boolean {
  if (destination === 'slack') return credentialName.trim().length > 0
  return destination !== 'webhook' || (typeof params.url === 'string' && params.url.trim().length > 0)
}

const EMPTY_FORM: {
  name: string
  trigger: string
  errorSignaturePattern: string
  workflowIds: string
  stalledMinutes: number
  channels: FormChannel[]
  cooldownSeconds: number
  enabled: boolean
} = {
  name: '',
  trigger: 'dlq.entry_created',
  errorSignaturePattern: '',
  workflowIds: '',
  stalledMinutes: 60,
  channels: [{ destination: 'slack', credentialName: '', params: {}, _key: newChannelKey() }],
  cooldownSeconds: ALERT_COOLDOWN_SECONDS_DEFAULT,
  enabled: true,
}

/**
 * Hydrate the flat form shape from a persisted `AlertPolicy`. The reverse
 * of `buildParameters` — used when the operator clicks Edit on a row so
 * every field renders pre-populated.
 */
function policyToForm(policy: AlertPolicy): typeof EMPTY_FORM {
  const params = (policy.parameters ?? {}) as Record<string, unknown>
  return {
    name: policy.name,
    trigger: policy.trigger,
    errorSignaturePattern:
      typeof params.errorSignaturePattern === 'string' ? params.errorSignaturePattern : '',
    workflowIds: Array.isArray(params.workflowIds) ? params.workflowIds.join(', ') : '',
    stalledMinutes: typeof params.stalledMinutes === 'number' ? params.stalledMinutes : 60,
    channels:
      policy.channels.length > 0
        ? policy.channels.map(normalizeChannel)
        : EMPTY_FORM.channels,
    cooldownSeconds: policy.cooldownSeconds,
    enabled: policy.enabled,
  }
}

// Undefined leaves the saved filters alone: this form has no field for them.
function buildParameters(form: typeof EMPTY_FORM): Record<string, unknown> | undefined {
  const workflowIds = form.workflowIds
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean)
  switch (form.trigger) {
    case 'dlq.entry_created':
      return {
        ...(form.errorSignaturePattern ? { errorSignaturePattern: form.errorSignaturePattern } : {}),
        ...(workflowIds.length ? { workflowIds } : {}),
      }
    case 'approval.stalled':
      return {
        stalledMinutes: form.stalledMinutes,
        ...(workflowIds.length ? { workflowIds } : {}),
      }
    case 'tool_approval.requested':
    case 'publish_request.created':
      return {
        ...(workflowIds.length ? { workflowIds } : {}),
      }
    case 'agent_gate.opened':
      return {}
    default:
      return undefined
  }
}

const ALERT_POLICY_TAGS = [PLATFORM_TAG, 'alert-policies', 'credentials', 'slack-interactions'] as const

export function AlertPoliciesPanel({ canWrite = true }: { canWrite?: boolean } = {}): React.ReactElement {
  const { t } = useT()
  const confirmDialog = useConfirm()
  const platformVersion = useInvalidationNonce(ALERT_POLICY_TAGS)
  const bumpPlatformVersion = useWorkflowStore((s) => s.bumpPlatformVersion)
  const addToast = useWorkflowStore((s) => s.addToast)

  const [policies, setPolicies] = useState<AlertPolicy[]>([])
  const [credentials, setCredentials] = useState<Credential[]>([])
  const [slackInteractions, setSlackInteractions] = useState<SlackInteractionConnection[]>([])
  const [loading, setLoading] = useState(true)
  const [showForm, setShowForm] = useState(false)
  const [form, setForm] = useState(EMPTY_FORM)
  const [editingId, setEditingId] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)

  function startEdit(policy: AlertPolicy): void {
    setForm(policyToForm(policy))
    setEditingId(policy.id)
    setShowForm(true)
  }

  function cancelForm(): void {
    setShowForm(false)
    setForm(EMPTY_FORM)
    setEditingId(null)
  }

  useEffect(() => {
    let cancelled = false
    setLoading(true)
    Promise.all([
      api('/alerts/policies').catch(() => ({ policies: [] })),
      api('/credentials').catch(() => []),
      api('/integrations/slack/interactions').catch(() => ({ connections: [] })),
    ])
      .then(([policyResp, credResp, slackResp]) => {
        if (cancelled) return
        const policyEnvelope = policyResp && typeof policyResp === 'object' && !Array.isArray(policyResp)
          ? policyResp as Record<string, unknown>
          : undefined
        setPolicies(Array.isArray(policyEnvelope?.policies) ? policyEnvelope.policies as AlertPolicy[] : [])
        setCredentials(Array.isArray(credResp) ? credResp as Credential[] : [])
        const slackEnvelope = slackResp && typeof slackResp === 'object' && !Array.isArray(slackResp)
          ? slackResp as { connections?: unknown }
          : undefined
        setSlackInteractions(Array.isArray(slackEnvelope?.connections)
          ? (slackEnvelope.connections as SlackInteractionConnection[]).filter((connection) =>
              typeof connection?.id === 'string'
              && typeof connection.name === 'string'
              && typeof connection.enabled === 'boolean')
          : [])
        setLoading(false)
      })
      .catch(() => {
        if (!cancelled) setLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [platformVersion])

  const slackCredentials = useMemo(() => credentials.filter((cred) => cred.kind === 'slack_webhook'), [credentials])

  async function submitPolicy(): Promise<void> {
    setSubmitting(true)
    try {
      const body = {
        name: form.name.trim(),
        trigger: form.trigger,
        parameters: buildParameters(form),
        channels: form.channels.filter(isFilled).map(serializeChannel),
        cooldownSeconds: form.cooldownSeconds,
        enabled: form.enabled,
      }
      if (editingId) {
        await api(`/alerts/policies/${editingId}`, {
          method: 'POST',
          body: JSON.stringify(body),
        })
        addToast(t('alerts.toast.updated'), 'success')
      } else {
        await api('/alerts/policies', { method: 'POST', body: JSON.stringify(body) })
        addToast(t('alerts.toast.created'), 'success')
      }
      setForm(EMPTY_FORM)
      setEditingId(null)
      setShowForm(false)
      bumpPlatformVersion(ALERT_POLICY_MUTATION_TAGS)
    } catch (err) {
      addToast(tApiError(err) || (t('alerts.toast.error')), 'error')
    } finally {
      setSubmitting(false)
    }
  }

  async function toggleEnabled(policy: AlertPolicy): Promise<void> {
    try {
      await api(`/alerts/policies/${policy.id}`, {
        method: 'POST',
        body: JSON.stringify({ enabled: !policy.enabled }),
      })
      addToast(t('alerts.toast.updated'), 'success')
      bumpPlatformVersion(ALERT_POLICY_MUTATION_TAGS)
    } catch (err) {
      addToast(tApiError(err) || (t('alerts.toast.error')), 'error')
    }
  }

  async function deletePolicy(policy: AlertPolicy): Promise<void> {
    if (!(await confirmDialog({ body: t('alerts.confirm.delete', { name: policy.name }), tone: 'danger' }))) return
    try {
      await api(`/alerts/policies/${policy.id}`, { method: 'DELETE' })
      addToast(t('alerts.toast.deleted'), 'success')
      bumpPlatformVersion(ALERT_POLICY_MUTATION_TAGS)
    } catch (err) {
      addToast(tApiError(err) || (t('alerts.toast.error')), 'error')
    }
  }

  // Range validation for the per-trigger numeric fields. Each flag only fires
  // for the field its trigger actually shows, so an out-of-range value left over
  // from another trigger can't block the submit. cooldown is always shown.
  const stalledMinutesInvalid =
    form.trigger === 'approval.stalled' && (form.stalledMinutes < 5 || form.stalledMinutes > 43200)
  const cooldownInvalid = form.cooldownSeconds < 60 || form.cooldownSeconds > 86400

  return (
    <section className="we-card we-alert-policies" aria-label={t('alerts.panel.title')}>
      <div className="we-card__header">
        <h3>
          <Bell size={16} aria-hidden /> {t('alerts.panel.title')}
        </h3>
        <Button variant="ghost" size="sm"
          type="button"

          disabled={!canWrite}
          onClick={() => {
            if (showForm) cancelForm()
            else setShowForm(true)
          }}
        >
          <Plus size={14} aria-hidden /> {t('alerts.panel.new')}
        </Button>
      </div>

      {showForm && (
        <div className="we-alert-policies__form" data-testid="alert-policy-form">
          <label>
            {t('alerts.form.name')}
            <input
              type="text"
              value={form.name}
              onChange={(e) => setForm({ ...form, name: e.target.value })}
              maxLength={120}
            />
          </label>
          <label>
            {t('alerts.form.trigger')}
            <select
              value={form.trigger}
              onChange={(e) => setForm({ ...form, trigger: e.target.value })}
              disabled={editingId !== null}
            >
              {ALERT_TRIGGERS.map((trigger) => (
                <option key={trigger} value={trigger}>
                  {t(`alerts.triggers.${trigger}`)}
                </option>
              ))}
            </select>
          </label>

          {form.trigger === 'dlq.entry_created' && (
            <>
              <label>
                {t('alerts.form.errorSignaturePattern')}
                <input
                  type="text"
                  value={form.errorSignaturePattern}
                  onChange={(e) => setForm({ ...form, errorSignaturePattern: e.target.value })}
                  placeholder={t('alerts.form.placeholder.errorSignaturePattern')}
                  maxLength={200}
                />
              </label>
              <label>
                {t('alerts.form.workflowIds')}
                <input
                  type="text"
                  value={form.workflowIds}
                  onChange={(e) => setForm({ ...form, workflowIds: e.target.value })}
                  placeholder={t('alerts.form.placeholder.workflowIds')}
                />
              </label>
            </>
          )}
          {form.trigger === 'approval.stalled' && (
            <label>
              {t('alerts.form.stalledMinutes')}
              <input
                type="number"
                value={form.stalledMinutes}
                min={5}
                max={43200}
                onChange={(e) => setForm({ ...form, stalledMinutes: Number(e.target.value) || 60 })}
                aria-invalid={stalledMinutesInvalid}
                aria-describedby={stalledMinutesInvalid ? 'alert-stalled-minutes-error' : undefined}
              />
              {stalledMinutesInvalid && (
                <span id="alert-stalled-minutes-error" className="helper-text helper-text--error" role="alert">
                  <AlertCircle size={13} aria-hidden="true" /> {t('alerts.error.stalledMinutes')}
                </span>
              )}
            </label>
          )}
          {(form.trigger === 'tool_approval.requested'
            || form.trigger === 'publish_request.created') && (
            <label>
              {t('alerts.form.workflowIds')}
              <input
                type="text"
                value={form.workflowIds}
                onChange={(e) => setForm({ ...form, workflowIds: e.target.value })}
                placeholder={t('alerts.form.placeholder.workflowIds')}
              />
            </label>
          )}

          <fieldset className="we-alert-policies__channels">
            <legend>{t('alerts.form.channels')}</legend>
            {form.channels.map((channel, idx) => {
              const dest = channel.destination
              const params = channel.params
              return (
                <div key={channel._key} className="we-alert-policies__channel">
                  <select
                    aria-label={t('alerts.form.channelDestination')}
                    value={dest}
                    onChange={(e) => {
                      const newChannels = [...form.channels]
                      newChannels[idx] = {
                        destination: e.target.value,
                        credentialName: '',
                        params: {},
                        _key: channel._key,
                      }
                      setForm({ ...form, channels: newChannels })
                    }}
                  >
                    {!isListed(ALERT_DESTINATIONS, dest) && (
                      <option value={dest} disabled>{t(`alerts.destinations.${dest}`)}</option>
                    )}
                    {ALERT_DESTINATIONS.map((d) => (
                      <option key={d} value={d}>
                        {t(`alerts.destinations.${d}`)}
                      </option>
                    ))}
                  </select>
                  {dest === 'slack' && (
                    <select
                      aria-label={t('alerts.form.slackWebhookCredential')}
                      value={channel.credentialName}
                      onChange={(e) => {
                        const newChannels = [...form.channels]
                        newChannels[idx] = { ...channel, credentialName: e.target.value }
                        setForm({ ...form, channels: newChannels })
                      }}
                    >
                      <option value="">{t('alerts.form.pickSlackWebhook')}</option>
                      {channel.credentialName && !slackCredentials.some((cred) => cred.name === channel.credentialName) && (
                        <option value={channel.credentialName}>{channel.credentialName}</option>
                      )}
                      {slackCredentials.map((cred) => (
                        <option key={cred.id} value={cred.name}>
                          {cred.name}
                        </option>
                      ))}
                    </select>
                  )}
                  {dest === 'webhook' && (
                    <input
                      type="url"
                      placeholder={t('alerts.form.placeholder.webhookUrl')}
                      aria-label={t('alerts.form.webhookUrl')}
                      value={(params as { url?: string }).url ?? ''}
                      onChange={(e) => {
                        const newChannels = [...form.channels]
                        newChannels[idx] = {
                          ...channel,
                          params: { ...params, url: e.target.value },
                        }
                        setForm({ ...form, channels: newChannels })
                      }}
                    />
                  )}
                  {dest === 'slack'
                    && form.trigger === 'recovery_item.created'
                    && (
                      <select
                        aria-label={t('alerts.form.slackInteraction')}
                        value={(params as { interactionConnectionId?: string }).interactionConnectionId ?? ''}
                        onChange={(e) => {
                          const newChannels = [...form.channels]
                          const interactionConnectionId = e.target.value
                          const nextParams = { ...params }
                          if (interactionConnectionId) nextParams.interactionConnectionId = interactionConnectionId
                          else delete nextParams.interactionConnectionId
                          newChannels[idx] = { ...channel, params: nextParams }
                          setForm({ ...form, channels: newChannels })
                        }}
                      >
                        <option value="">{t('alerts.form.slackInteractionNone')}</option>
                        {slackInteractions.map((connection) => (
                          <option key={connection.id} value={connection.id} disabled={!connection.enabled}>
                            {connection.enabled
                              ? connection.name
                              : t('alerts.form.slackInteractionDisabled', { name: connection.name })}
                          </option>
                        ))}
                      </select>
                    )}
                  <Button variant="ghost" size="sm"
                    type="button"

                    onClick={() => {
                      const newChannels = form.channels.filter((_, i) => i !== idx)
                      setForm({
                        ...form,
                        channels: newChannels.length > 0 ? newChannels : EMPTY_FORM.channels,
                      })
                    }}
                  >
                    <Trash2 size={12} aria-hidden />
                  </Button>
                </div>
              )
            })}
            {form.channels.length < 5 && (
              <Button variant="ghost" size="sm"
                type="button"

                onClick={() =>
                  setForm({
                    ...form,
                    channels: [
                      ...form.channels,
                      { destination: 'slack', credentialName: '', params: {}, _key: newChannelKey() },
                    ],
                  })
                }
              >
                + {t('alerts.form.addChannel')}
              </Button>
            )}
          </fieldset>

          <label>
            {t('alerts.form.cooldownSeconds')}
            <input
              type="number"
              value={form.cooldownSeconds}
              min={60}
              max={86400}
              onChange={(e) => setForm({ ...form, cooldownSeconds: Number(e.target.value) || 900 })}
              aria-invalid={cooldownInvalid}
              aria-describedby={cooldownInvalid ? 'alert-cooldown-error' : undefined}
            />
            {cooldownInvalid && (
              <span id="alert-cooldown-error" className="helper-text helper-text--error" role="alert">
                <AlertCircle size={13} aria-hidden="true" /> {t('alerts.error.cooldownSeconds')}
              </span>
            )}
          </label>
          <SwitchField
            checked={form.enabled}
            label={t('alerts.form.enabled')}
            onChange={(e) => setForm({ ...form, enabled: e.target.checked })}
          />

          <div className="we-alert-policies__form-actions">
            <Button variant="primary" size="sm"
              type="button"

              onClick={submitPolicy}
              disabled={!canWrite || submitting || form.name.trim().length === 0 || stalledMinutesInvalid || cooldownInvalid}
            >
              {submitting
                ? t('alerts.form.submitting')
                : editingId
                ? t('alerts.form.saveChanges')
                : t('alerts.form.save')}
            </Button>
            <Button variant="ghost" size="sm"
              type="button"

              onClick={cancelForm}
            >
              {t('common.cancel')}
            </Button>
          </div>
        </div>
      )}

      <div className="we-alert-policies__list" data-testid="alert-policies-list">
        {loading && <LoadingSkeleton rows={3} label={t('common.loading')} />}
        {!loading && policies.length === 0 && (
          <EmptyState
            icon={<BellOff />}
            kicker={t('alerts.panel.emptyKicker')}
            body={t('alerts.panel.empty')}
            cta={showForm ? undefined : { label: t('alerts.panel.new'), onClick: () => setShowForm(true) }}
            testId="alert-policies-empty"
          />
        )}
        {!loading &&
          policies.map((policy) => (
            <div key={policy.id} className="we-list-row" data-testid="alert-policy-row">
              <div className="we-list-row__main">
                <strong>{policy.name}</strong>
                <span className="we-pill" data-tone="neutral">
                  {t(`alerts.triggers.${policy.trigger}`)}
                </span>
                {policy.supported === false && (
                  <span className="we-pill" data-tone="warning">{t('alerts.panel.unsupported')}</span>
                )}
                <span className="we-list-row__hint">
                  {t('alerts.row.cooldown', { seconds: policy.cooldownSeconds })} ·{' '}
                  {t('alerts.row.channels', { count: policy.channels.length })}
                </span>
              </div>
              <div className="we-list-row__actions">
                <Button variant="ghost" size="sm"
                  type="button"

                  onClick={() => startEdit(policy)}
                  disabled={!canWrite || !isListed(ALERT_TRIGGERS, policy.trigger)}
                  aria-label={t('common.edit')}
                  data-testid="alert-policy-edit"
                >
                  <Pencil size={14} />
                </Button>
                <Button variant="ghost" size="sm"
                  type="button"

                  onClick={() => toggleEnabled(policy)}
                  disabled={!canWrite || (policy.supported === false && !policy.enabled)}
                  aria-label={
                    policy.enabled ? t('alerts.action.disable') : t('alerts.action.enable')
                  }
                >
                  {policy.enabled ? <ToggleRight size={14} /> : <ToggleLeft size={14} />}
                </Button>
                <Button variant="ghost" size="sm"
                  type="button"

                  onClick={() => deletePolicy(policy)}
                  disabled={!canWrite}
                  aria-label={t('common.delete')}
                >
                  <Trash2 size={14} />
                </Button>
              </div>
            </div>
          ))}
      </div>
    </section>
  )
}
