/**
 * Settings > Agents & access: every key a kind of write needs, who holds it,
 * and the result the runtime reaches. Organization keys and the
 * always-ask-a-person list are edited in place; server keys are read-only.
 * A focus scopes the selected actor's row to that actor.
 */

import { useEffect, useState, type ReactNode } from 'react'
import { CircleCheck, CircleX, X } from 'lucide-react'

import { api, contractApi } from '../api'
import { tApiError, useT } from '../i18n'
import type { Translate } from '../i18n/resources'
import { currentSessionOrganization } from '../identity-context'
import type { ApiResponse } from '../lib/api-types.generated'
import { isGetWriteKeysResponse } from '../lib/api-guards/operations/GetWriteKeys'
import { formatList } from '../lib/format-list'
import { readToolCatalog } from '../lib/list-contract'
import { PLATFORM_TAG } from '../lib/query-cache'
import { useRead, type Read } from '../lib/use-read'
import { setToolApprovalRequired } from '../lib/tool-approval-policy'
import { canUseGate } from '../settings-sections'
import { useWorkflowStore } from '../store'
import { LoadingSkeleton } from './LoadingSkeleton'
import { Button } from './ui/Button'
import { SelectControl } from './ui/Form'
import { StatusSummary } from './ui/StatusSummary'
import { SwitchField } from './ui/SwitchField'
import './WriteKeysPanel.css'

type WriteKeys = ApiResponse<'GET /write-keys'>
type Result = WriteKeys['mcp']['result']
type KeyState = { on: boolean; label: string; detail?: ReactNode }

/** The actor the table speaks about: one agent client, the stdio operator, agent steps or one outbound server. */
export type WriteKeysFocus =
  | { kind: 'mcp'; agent?: { id: string; name: string } }
  | { kind: 'agent' }
  | { kind: 'client'; connection: string }

const KINDS = ['mcp', 'agent', 'client'] as const
type Kind = typeof KINDS[number]
const COLUMNS = ['writeKeys.column.server', 'writeKeys.column.organization', 'writeKeys.column.actor'] as const
const WRITE_KEY_TAGS = [PLATFORM_TAG, 'org-config', 'agent-clients', 'mcp', 'workflows'] as const
const LISTED = 2

const RESULT_TONE: Record<Result, string> = {
  allowed: 'success', blocked_by_server: 'danger', blocked_by_consent: 'danger', blocked_by_ceiling: 'warning',
}

function Key({ on, label, detail, testId }: KeyState & { testId: string }) {
  const Icon = on ? CircleCheck : CircleX
  return (
    <div className="we-write-keys__key" data-on={on} data-testid={testId}>
      <Icon size={16} aria-hidden="true" className="we-write-keys__icon" />
      <span>
        <span className="we-write-keys__key-label">{label}</span>
        {detail && <span className="we-write-keys__detail">{detail}</span>}
      </span>
    </div>
  )
}

/** A setting name that may wrap only after its underscores. */
function Setting({ name }: { name: string }) {
  return <code>{name.split('_').map((part, index) => index === 0 ? part : <span key={index}>_<wbr />{part}</span>)}</code>
}

/** The first names in the locale's list form, then "+N more". */
function listed(names: readonly string[], t: Translate): string {
  const shown = formatList(names.slice(0, LISTED), 'unit')
  return names.length > LISTED ? `${shown} ${t('writeKeys.more', { count: names.length - LISTED })}` : shown
}

type Scoped = { key: KeyState; result: Result }

/** The result for an actor with no write tool: a server or organization key that is off comes first. */
function keyFirst(kindResult: Result): Result {
  return kindResult === 'blocked_by_server' || kindResult === 'blocked_by_consent' ? kindResult : 'blocked_by_ceiling'
}

/** Key 3 and the result for the focused actor alone; null when the focus is not on this row. */
function scopedKey(data: WriteKeys, kind: Kind, focus: WriteKeysFocus | undefined, t: Translate): Scoped | null {
  if (!focus || focus.kind !== kind) return null
  if (focus.kind === 'mcp') {
    const agent = focus.agent
    const gate = agent ? data.mcp.agents.find(candidate => candidate.id === agent.id) : data.mcp.operator
    const tools = gate?.writeTools ?? []
    return {
      key: tools.length > 0
        ? { on: true, label: t('writeKeys.actor.mcp.inCeiling'), detail: t('writeKeys.actor.mcp.writeTools', { count: tools.length }) }
        : { on: false, label: t('writeKeys.actor.mcp.readOnlyOne') },
      // A client the keys do not list (revoked or expired) writes nothing; the first two keys still name their own refusal.
      result: gate?.result ?? keyFirst(data.mcp.result),
    }
  }
  if (focus.kind === 'client') {
    const tools = data.client.tools.filter(tool => tool.connection === focus.connection).map(tool => tool.tool)
    const result = tools.length > 0 ? data.client.result : keyFirst(data.client.result)
    return {
      key: tools.length > 0
        ? { on: true, label: t('writeKeys.actor.client.on', { count: tools.length }) }
        : { on: false, label: t('writeKeys.actor.client.off') },
      result,
    }
  }
  return null
}

/** Key 3: whether any actor of this kind would write once keys 1 and 2 are on. */
function actorKey(data: WriteKeys, kind: Kind, t: Translate): KeyState {
  if (kind === 'mcp') {
    const { agents, operator } = data.mcp
    const clients = agents.filter(agent => agent.writeTools.length > 0)
    const writers = clients.map(agent => t('writeKeys.actor.mcp.named', { name: agent.name, count: agent.writeTools.length }))
    if (operator && operator.writeTools.length > 0) {
      writers.unshift(t('writeKeys.actor.mcp.operator', { count: operator.writeTools.length }))
    }
    if (writers.length > 0) {
      const label = clients.length > 0 ? t('writeKeys.actor.mcp.on', { count: clients.length }) : t('writeKeys.actor.mcp.operatorOnly')
      return { on: true, label, detail: listed(writers, t) }
    }
    const detail = operator?.setting
      ? <>{t('writeKeys.actor.mcp.operatorOff')} · <Setting name={operator.setting} /></>
      : agents.length === 0 ? t('writeKeys.actor.mcp.noAgents') : t('writeKeys.actor.mcp.readOnly', { count: agents.length })
    return { on: false, label: t('writeKeys.actor.mcp.off'), detail }
  }
  if (kind === 'agent') {
    const name = (step: WriteKeys['agent']['steps'][number]) => `${step.workflowName} › ${step.label || step.nodeId}`
    const writing: string[] = []
    const waiting: string[] = []
    for (const step of data.agent.steps) (step.approvalOnEveryPath ? writing : waiting).push(name(step))
    if (writing.length > 0) {
      return {
        on: true,
        label: t('writeKeys.actor.agent.on', { count: writing.length }),
        detail: <>
          {listed(writing, t)}
          {waiting.length > 0 && <span className="we-write-keys__note">{t('writeKeys.actor.agent.alsoWaiting', { count: waiting.length })}</span>}
        </>,
      }
    }
    return waiting.length > 0
      ? { on: false, label: t('writeKeys.actor.agent.noApproval', { count: waiting.length }), detail: listed(waiting, t) }
      : { on: false, label: t('writeKeys.actor.agent.off') }
  }
  const tools = data.client.tools
  if (tools.length === 0) return { on: false, label: t('writeKeys.actor.client.off') }
  return { on: true, label: t('writeKeys.actor.client.on', { count: tools.length }), detail: listed([...new Set(tools.map(tool => tool.connection))], t) }
}

const readWriteKeys = () => contractApi('GET /write-keys', '/v1/write-keys', undefined, { guard: isGetWriteKeysResponse })

/** The keys every write needs, read once for the roster and the table. */
export function useWriteKeys(enabled: boolean): Read<WriteKeys> {
  return useRead(enabled ? readWriteKeys : null, WRITE_KEY_TAGS, 'writeKeys.error.load')
}

export function WriteKeysPanel({ keys, focus }: { keys: Read<WriteKeys>; focus?: WriteKeysFocus }) {
  const { t } = useT()
  const canEdit = useWorkflowStore(state =>
    canUseGate(currentSessionOrganization(state.identityContext), 'admin', 'org.config.write'))
  const addToast = useWorkflowStore(state => state.addToast)
  const bumpPlatformVersion = useWorkflowStore(state => state.bumpPlatformVersion)
  const { state: load, reload, setState: setLoad } = keys
  const [busy, setBusy] = useState(false)

  if (load.kind === 'forbidden') return null
  const [server, organization, actor] = COLUMNS.map(column => t(column))

  const save = async (write: () => Promise<void>): Promise<boolean> => {
    setBusy(true)
    try {
      await write()
      return true
    } catch (error) {
      addToast(tApiError(error) || t('writeKeys.error.save'), 'error')
      return false
    } finally {
      setBusy(false)
    }
  }

  // The result column is the server's verdict, so a consent change reads the keys again.
  const setConsent = (key: string, on: boolean) => save(async () => {
    await api('/org/config', { method: 'POST', body: JSON.stringify({ key, value: on }) })
    bumpPlatformVersion(['org-config'])
  })

  const setApprovalRequired = (tool: string, required: boolean) => save(async () => {
    const tools = await setToolApprovalRequired(tool, required)
    if (tools) setLoad(current => current.kind === 'ready' ? { kind: 'ready', data: { ...current.data, approvalRequired: tools } } : current)
    // A read already in flight predates this edit; reading again supersedes it.
    reload()
  })

  return (
    <section className="we-write-keys" aria-labelledby="write-keys-title" data-testid="write-keys-panel">
      <header className="we-write-keys__header">
        <h4 id="write-keys-title">{t('writeKeys.title')}</h4>
        <p>{t('writeKeys.intro')}</p>
      </header>
      {load.kind === 'loading' && <LoadingSkeleton rows={4} label={t('common.loading')} />}
      {load.kind === 'error' && (
        <StatusSummary
          role="alert"
          tone="danger"
          title={load.message}
          actions={<Button size="sm" variant="secondary" onClick={reload}>{t('common.retry')}</Button>}
        />
      )}
      {load.kind === 'ready' && (
        <table className="we-write-keys__table">
          <thead>
            <tr>
              <th scope="col">{t('writeKeys.column.kind')}</th>
              {[server, organization, actor].map(label => <th key={label} scope="col">{label}</th>)}
              <th scope="col">{t('writeKeys.column.result')}</th>
            </tr>
          </thead>
          <tbody>
            {KINDS.map(kind => {
              const row = load.data[kind]
              const consentLabel = t(`writeKeys.consent.${kind}.${row.consent.on ? 'on' : 'off'}`)
              const scoped = scopedKey(load.data, kind, focus, t)
              const result = scoped?.result ?? row.result
              const named = focus?.kind !== kind ? null
                : focus.kind === 'mcp' ? focus.agent?.name ?? null
                : focus.kind === 'client' ? focus.connection : null
              return (
                <tr key={kind} data-testid={`write-keys-row-${kind}`} data-focused={focus?.kind === kind || undefined}>
                  <th scope="row">
                    <span className="we-write-keys__kind">{t(`writeKeys.kind.${kind}.label`)}</span>
                    <span className="we-write-keys__detail">
                      {named ? t(`writeKeys.kind.${kind}.hintNamed`, { name: named }) : t(`writeKeys.kind.${kind}.hint`)}
                    </span>
                  </th>
                  <td data-label={server}>
                    <Key
                      on={row.server.on}
                      label={t(`writeKeys.server.${kind}.${row.server.on ? 'on' : 'off'}`)}
                      detail={row.server.setting && <>{t('writeKeys.server.holder')} · <Setting name={row.server.setting} /></>}
                      testId={`write-keys-server-${kind}`}
                    />
                  </td>
                  <td data-label={organization}>
                    {canEdit
                      ? (
                        <div className="we-write-keys__consent" data-on={row.consent.on}>
                          <SwitchField
                            inline
                            checked={row.consent.on}
                            disabled={busy}
                            label={consentLabel}
                            hint={row.consent.on ? undefined : t('writeKeys.consent.turnOn')}
                            data-testid={`write-keys-consent-${kind}`}
                            onChange={event => void setConsent(row.consent.key, event.target.checked)}
                          />
                        </div>
                      )
                      : (
                        <Key
                          on={row.consent.on}
                          label={consentLabel}
                          detail={row.consent.on ? undefined : t('writeKeys.consent.holder')}
                          testId={`write-keys-consent-${kind}`}
                        />
                      )}
                  </td>
                  <td data-label={actor}>
                    <Key {...(scoped?.key ?? actorKey(load.data, kind, t))} testId={`write-keys-actor-${kind}`} />
                  </td>
                  <td data-label={t('writeKeys.column.result')}>
                    <span className="we-pill" data-tone={RESULT_TONE[result]} data-testid={`write-keys-result-${kind}`}>
                      {t(`writeKeys.result.${result}`)}
                    </span>
                  </td>
                </tr>
              )
            })}
            <ApprovalRow
              tools={load.data.approvalRequired}
              canEdit={canEdit}
              busy={busy}
              onChange={setApprovalRequired}
            />
            <tr className="we-write-keys__approval" data-testid="write-keys-row-second-person">
              <th scope="row">
                <span className="we-write-keys__kind">{t('writeKeys.secondPerson.label')}</span>
              </th>
              <td colSpan={3}>
                {canEdit
                  ? (
                    <SwitchField
                      inline
                      checked={load.data.approvalsRequireSecondPerson}
                      disabled={busy}
                      label={t(load.data.approvalsRequireSecondPerson ? 'writeKeys.secondPerson.on' : 'writeKeys.secondPerson.off')}
                      data-testid="write-keys-second-person-switch"
                      onChange={event => void setConsent('approvals.requireSecondPerson', event.target.checked)}
                    />
                  )
                  : (
                    <Key
                      on={load.data.approvalsRequireSecondPerson}
                      label={t(load.data.approvalsRequireSecondPerson ? 'writeKeys.secondPerson.on' : 'writeKeys.secondPerson.off')}
                      testId="write-keys-second-person-state"
                    />
                  )}
              </td>
              <td className="we-write-keys__applies">{t('writeKeys.secondPerson.hint')}</td>
            </tr>
          </tbody>
        </table>
      )}
    </section>
  )
}

/** Built-in tools that wait for a person before every call, from anyone. */
function ApprovalRow({ tools, canEdit, busy, onChange }: {
  tools: readonly string[]
  canEdit: boolean
  busy: boolean
  onChange: (tool: string, required: boolean) => Promise<boolean>
}) {
  const { t } = useT()
  const addToast = useWorkflowStore(state => state.addToast)
  const [editing, setEditing] = useState(false)
  const [catalog, setCatalog] = useState<string[] | null>(null)
  const [choice, setChoice] = useState('')

  useEffect(() => {
    if (!editing || catalog) return
    let cancelled = false
    readToolCatalog()
      .then(rows => { if (!cancelled) setCatalog(rows.map(row => row.name).sort()) })
      .catch((error: unknown) => {
        if (cancelled) return
        // Closing the editor lets "Edit list" try again.
        addToast(tApiError(error) || t('writeKeys.approval.catalogError'), 'error')
        setEditing(false)
      })
    return () => { cancelled = true }
  }, [editing, catalog, addToast, t])

  const addable = (catalog ?? []).filter(name => !tools.includes(name))
  const add = async () => {
    if (choice && await onChange(choice, true)) setChoice('')
  }

  return (
    <tr className="we-write-keys__approval" data-testid="write-keys-row-approval">
      <th scope="row">
        <span className="we-write-keys__kind">{t('writeKeys.approval.label')}</span>
      </th>
      <td colSpan={3}>
        <div className="we-write-keys__tools">
          {tools.length === 0 && <span className="we-write-keys__detail">{t('writeKeys.approval.empty')}</span>}
          {tools.map(tool => (
            <span key={tool} className="we-pill we-list-row__tag we-write-keys__tool" data-tone="warning" data-testid="write-keys-approval-tool">
              {tool}
              {editing && (
                <button
                  type="button"
                  className="we-list-row__tag-remove"
                  aria-label={t('writeKeys.approval.remove', { tool })}
                  disabled={busy}
                  onClick={() => void onChange(tool, false)}
                >
                  <X size={12} aria-hidden="true" />
                </button>
              )}
            </span>
          ))}
          {canEdit && (
            <span className="we-write-keys__add">
              {editing && (
                <>
                  <SelectControl
                    aria-label={t('writeKeys.approval.pick')}
                    value={choice}
                    disabled={catalog === null}
                    onChange={event => setChoice(event.target.value)}
                    data-testid="write-keys-approval-pick"
                  >
                    <option value="">{t('writeKeys.approval.pick')}</option>
                    {addable.map(name => <option key={name} value={name}>{name}</option>)}
                  </SelectControl>
                  <Button size="sm" variant="secondary" disabled={!choice || busy} onClick={() => void add()} data-testid="write-keys-approval-add">
                    {t('writeKeys.approval.add')}
                  </Button>
                </>
              )}
              <Button size="sm" variant="secondary" onClick={() => setEditing(open => !open)} aria-expanded={editing} data-testid="write-keys-approval-edit">
                {t(editing ? 'writeKeys.approval.done' : 'writeKeys.approval.edit')}
              </Button>
            </span>
          )}
        </div>
      </td>
      <td className="we-write-keys__applies">{t('writeKeys.approval.hint')}</td>
    </tr>
  )
}
