/**
 * Per-node-type config editor mounted inside the Inspector. A type-switch
 * with a branch per supported `nodeType`, dispatching to small per-branch
 * sub-forms. The `mcp_tool` branch delegates to `McpToolConfigField` for
 * the async connection / tool dropdown pair.
 *
 * Used by:
 * - `InspectorPanel.tsx` (rendered inside the per-node card).
 */

import { useEffect, useRef, useState } from 'react'
import { publicApiUrl } from '../api'
import type { JsonObject, SavedWorkflow, ToolSchema, WorkflowGraphEdge, WorkflowGraphNode, WorkflowInputSchemaShape } from '../types'
import { Trans, useT } from '../i18n'
import { McpToolConfigField } from './McpToolConfigField'
import { ResilienceFieldset } from './ResilienceFieldset'
import { BranchRuleEditor } from './BranchRuleEditor'
import { HttpConfigEditor } from './HttpConfigEditor'
import { AiConfigEditor } from './AiConfigEditor'
import { ToolConfigEditor } from './ToolConfigEditor'
import { ToolInputEditor } from './ToolInputEditor'
import { ToolPicker } from './ToolPicker'
import {
  ApprovalConfigEditor,
  HumanFormConfigEditor,
  ScheduleConfigEditor,
  WaitUntilConfigEditor,
} from './TimingConfigEditors'
import {
  asJsonObject,
  fieldId,
  JsonConfigField,
  OptionalNumberConfigField,
  readConfigNumber,
  readConfigString,
  TextareaConfigField,
  TextConfigField,
} from './quick-config-fields'
import { FormField } from './ui/Form'
import { SwitchField } from './ui/SwitchField'
import { TriggerEventReplayPanel } from './TriggerEventReplayPanel'

// Mirrors `src/lib.workflowVersionMax` without importing the runtime
// barrel into this lazy authoring chunk and perturbing the production split.
const SUBWORKFLOW_VERSION_MAX = 2_147_483_647
const LOOP_DEFAULT_CONCURRENCY = 4
const LOOP_MAX_CONCURRENCY = 20
const DEDUPE_WINDOW_MIN = 1
const DEDUPE_WINDOW_MAX = 2_592_000
const DEDUPE_WINDOW_DEFAULT = 3_600

function isValidDedupeWindow(value: string): boolean {
  if (!/^\d+$/.test(value)) return false
  const parsed = Number(value)
  return Number.isSafeInteger(parsed) && parsed >= DEDUPE_WINDOW_MIN && parsed <= DEDUPE_WINDOW_MAX
}

function isPositiveVersion(value: string): boolean {
  if (!/^\d+$/.test(value)) return false
  const parsed = Number(value)
  return Number.isSafeInteger(parsed) && parsed > 0 && parsed <= SUBWORKFLOW_VERSION_MAX
}

function SubworkflowVersionField({ nodeId, value, onChange }: {
  nodeId: string
  value: unknown
  onChange: (version: number | string | undefined) => void
}) {
  const { t } = useT()
  const renderedValue = value === undefined ? '' : String(value)
  const [draft, setDraft] = useState(renderedValue)
  const [invalid, setInvalid] = useState(Boolean(renderedValue) && !isPositiveVersion(renderedValue))
  const id = fieldId(nodeId, 'subworkflow version')

  useEffect(() => {
    setDraft(renderedValue)
    setInvalid(Boolean(renderedValue) && !isPositiveVersion(renderedValue))
  }, [nodeId, renderedValue])

  const commit = () => {
    const normalized = draft.trim()
    if (!normalized) {
      setInvalid(false)
      setDraft('')
      if (value !== undefined) onChange(undefined)
      return
    }
    if (!isPositiveVersion(normalized)) {
      setInvalid(true)
      if (value !== normalized) onChange(normalized)
      return
    }
    const version = Number(normalized)
    setInvalid(false)
    setDraft(String(version))
    if (value !== version) onChange(version)
  }

  return (
    <div data-testid="subworkflow-version-field">
      <FormField
        id={id}
        label={t('rightPanel.quickConfig.subworkflowVersion')}
        error={invalid ? t('rightPanel.quickConfig.subworkflowVersionInvalid') : undefined}
        hint={!invalid
          ? draft.trim()
            ? t('rightPanel.quickConfig.subworkflowVersionPinnedHelper', { version: draft.trim() })
            : t('rightPanel.quickConfig.subworkflowVersionLatestHelper')
          : undefined}
      >
        {controlProps => (
          <input
            {...controlProps}
            type="number"
            inputMode="numeric"
            min="1"
            max={SUBWORKFLOW_VERSION_MAX}
            step="1"
            value={draft}
            placeholder={t('rightPanel.quickConfig.subworkflowVersionPlaceholder')}
            onChange={event => {
              const next = event.target.value
              const normalized = next.trim()
              const nextInvalid = Boolean(normalized) && !isPositiveVersion(normalized)
              setDraft(next)
              setInvalid(nextInvalid)
              if (nextInvalid) {
                // Keep malformed authoring in the canonical workflow draft so
                // global validation blocks Cmd/Ctrl+S instead of saving the last
                // valid version hidden behind this local input state.
                if (value !== normalized) onChange(normalized)
                return
              }
              if (!normalized) {
                if (value !== undefined) onChange(undefined)
                return
              }
              const version = Number(normalized)
              if (value !== version) onChange(version)
            }}
            onBlur={commit}
            onKeyDown={event => {
              if (event.key === 'Enter') {
                event.preventDefault()
                commit()
              }
            }}
          />
        )}
      </FormField>
    </div>
  )
}

const KNOWN_WEBHOOK_PROVIDERS = new Set(['github', 'generic_hmac'])

function WebhookReceivedConfigEditor({
  nodeId,
  config,
  currentWorkflowId,
  patch,
  replaceKeys,
}: {
  nodeId: string
  config: JsonObject
  currentWorkflowId?: string
  patch: (next: JsonObject) => void
  replaceKeys: (keys: string[], next: Record<string, unknown>) => void
}) {
  const { t } = useT()
  const provider = readConfigString(config, 'provider')
  const allowedEventsText = Array.isArray(config.allowedEvents)
    ? config.allowedEvents.filter((entry): entry is string => typeof entry === 'string').join(', ')
    : ''
  const dedupeKeyExpr = readConfigString(config, 'dedupeKeyExpr')
  const renderedDedupeWindow = config.dedupeWindowSeconds === undefined || config.dedupeWindowSeconds === null
    ? ''
    : String(config.dedupeWindowSeconds)
  const [eventsDraft, setEventsDraft] = useState(allowedEventsText)
  const [dedupeExprDraft, setDedupeExprDraft] = useState(dedupeKeyExpr)
  const [dedupeWindowDraft, setDedupeWindowDraft] = useState(renderedDedupeWindow)
  const [dedupeWindowInvalid, setDedupeWindowInvalid] = useState(
    Boolean(renderedDedupeWindow) && !isValidDedupeWindow(renderedDedupeWindow),
  )
  const prevNodeIdRef = useRef(nodeId)

  useEffect(() => {
    const nodeChanged = prevNodeIdRef.current !== nodeId
    prevNodeIdRef.current = nodeId
    setEventsDraft(prev => {
      if (nodeChanged) return allowedEventsText
      const normalizedPrev = prev.split(',').map(item => item.trim()).filter(Boolean).join(', ')
      return normalizedPrev === allowedEventsText ? prev : allowedEventsText
    })
  }, [nodeId, allowedEventsText])

  useEffect(() => {
    setDedupeExprDraft(prev => (prev.trim() === dedupeKeyExpr ? prev : dedupeKeyExpr))
  }, [nodeId, dedupeKeyExpr])

  useEffect(() => {
    setDedupeWindowDraft(renderedDedupeWindow)
    setDedupeWindowInvalid(Boolean(renderedDedupeWindow) && !isValidDedupeWindow(renderedDedupeWindow))
  }, [nodeId, renderedDedupeWindow])

  const hasDedupeKey = dedupeExprDraft.trim().length > 0
  const knownProvider = KNOWN_WEBHOOK_PROVIDERS.has(provider)
  const callbackUrl = knownProvider && currentWorkflowId
    ? publicApiUrl(`/webhooks/inbound/${encodeURIComponent(provider)}/${encodeURIComponent(currentWorkflowId)}/${encodeURIComponent(nodeId)}`)
    : ''

  return (
    <section className="quick-config">
      <div className="section-kicker">{t('rightPanel.quickConfig.kicker')}</div>
      <FormField id={fieldId(nodeId, 'Webhook provider')} label={t('rightPanel.quickConfig.webhookProvider')}>
        {controlProps => (
          <select
            {...controlProps}
            value={provider}
            onChange={event => {
              const next = event.target.value
              if (next) {
                replaceKeys(['endpointKey'], { provider: next })
              } else {
                replaceKeys(['provider', 'webhookCredential', 'allowedEvents'], {})
              }
            }}
          >
            <option value="">{t('rightPanel.quickConfig.webhookProviderApi')}</option>
            <option value="github">GitHub (HMAC-SHA256)</option>
            <option value="generic_hmac">{t('rightPanel.quickConfig.webhookProviderGenericHmac')}</option>
            {provider && !knownProvider ? <option value={provider}>{provider}</option> : null}
          </select>
        )}
      </FormField>
      {!provider ? (
        <>
          <TextConfigField
            scope={nodeId}
            label={t('rightPanel.quickConfig.webhookEndpointKey')}
            value={readConfigString(config, 'endpointKey')}
            onChange={value => patch({ endpointKey: value })}
          />
          <p className="helper-text">{t('rightPanel.quickConfig.webhookReceivedHelper')}</p>
        </>
      ) : (
        <>
          <TextConfigField
            scope={nodeId}
            label={t('rightPanel.quickConfig.pagerdutyWebhookCredential')}
            value={readConfigString(config, 'webhookCredential')}
            onChange={value => patch({ webhookCredential: value })}
          />
          <FormField id={fieldId(nodeId, 'Allowed events')} label={t('rightPanel.quickConfig.webhookAllowedEvents')}>
            {controlProps => (
              <input
                {...controlProps}
                value={eventsDraft}
                placeholder="pull_request.opened, issues.opened"
                onChange={event => {
                  const value = event.target.value
                  setEventsDraft(value)
                  const parsed = value.split(',').map(item => item.trim()).filter(Boolean)
                  if (parsed.length > 0) {
                    patch({ allowedEvents: parsed })
                  } else {
                    replaceKeys(['allowedEvents'], {})
                  }
                }}
              />
            )}
          </FormField>
          <FormField id={fieldId(nodeId, 'Webhook callback')} label={t('rightPanel.quickConfig.webhookCallbackUrl')} controlClassName="mono">
            {controlProps => (
              <input
                {...controlProps}
                readOnly
                value={callbackUrl}
                placeholder={t('rightPanel.quickConfig.pagerdutyCallbackUnavailable')}
              />
            )}
          </FormField>
        </>
      )}
      <FormField
        id={fieldId(nodeId, 'Deduplication key')}
        label={t('rightPanel.quickConfig.webhookDedupeKey')}
        controlClassName="mono"
      >
        {controlProps => (
          <input
            {...controlProps}
            value={dedupeExprDraft}
            maxLength={256}
            placeholder="{{trigger.pull_request.id}}"
            onChange={event => {
              const raw = event.target.value
              const trimmed = raw.trim()
              setDedupeExprDraft(raw)
              if (!trimmed) {
                setDedupeWindowDraft('')
                setDedupeWindowInvalid(false)
                replaceKeys(['dedupeKeyExpr', 'dedupeWindowSeconds'], {})
                return
              }
              const wasEmpty = dedupeKeyExpr.trim() === ''
              if (wasEmpty && config.dedupeWindowSeconds === undefined) {
                setDedupeWindowDraft(String(DEDUPE_WINDOW_DEFAULT))
                setDedupeWindowInvalid(false)
                patch({ dedupeKeyExpr: trimmed, dedupeWindowSeconds: DEDUPE_WINDOW_DEFAULT })
              } else {
                patch({ dedupeKeyExpr: trimmed })
              }
            }}
            onBlur={() => {
              const trimmed = dedupeExprDraft.trim()
              if (trimmed !== dedupeExprDraft) setDedupeExprDraft(trimmed)
            }}
          />
        )}
      </FormField>
      <FormField
        id={fieldId(nodeId, 'Deduplication window')}
        label={t('rightPanel.quickConfig.webhookDedupeWindow')}
        error={hasDedupeKey && dedupeWindowInvalid ? t('rightPanel.quickConfig.webhookDedupeWindowInvalid') : undefined}
      >
        {controlProps => (
          <input
            {...controlProps}
            type="number"
            inputMode="numeric"
            min={DEDUPE_WINDOW_MIN}
            max={DEDUPE_WINDOW_MAX}
            step="1"
            disabled={!hasDedupeKey}
            value={hasDedupeKey ? dedupeWindowDraft : ''}
            placeholder={String(DEDUPE_WINDOW_DEFAULT)}
            onChange={event => {
              const raw = event.target.value
              const normalized = raw.trim()
              setDedupeWindowDraft(raw)
              if (!normalized) {
                setDedupeWindowInvalid(false)
                if (config.dedupeWindowSeconds !== undefined) {
                  replaceKeys(['dedupeWindowSeconds'], {})
                }
                return
              }
              if (!isValidDedupeWindow(normalized)) {
                setDedupeWindowInvalid(true)
                return
              }
              const parsed = Number(normalized)
              setDedupeWindowInvalid(false)
              if (config.dedupeWindowSeconds !== parsed) {
                patch({ dedupeWindowSeconds: parsed })
              }
            }}
            onBlur={() => {
              const normalized = dedupeWindowDraft.trim()
              if (normalized && isValidDedupeWindow(normalized)) {
                setDedupeWindowDraft(String(Number(normalized)))
              }
            }}
          />
        )}
      </FormField>
      {currentWorkflowId && <TriggerEventReplayPanel workflowId={currentWorkflowId} />}
    </section>
  )
}

export function QuickConfigEditor({
  nodeId,
  type,
  config,
  tools,
  workflowNodes,
  workflowEdges,
  workflowInputs,
  workflows = [],
  currentWorkflowId,
  onUpdate,
}: {
  nodeId: string
  type: string
  config: JsonObject
  tools: ToolSchema[]
  workflowNodes: WorkflowGraphNode[]
  workflowEdges: WorkflowGraphEdge[]
  workflowInputs?: WorkflowInputSchemaShape
  workflows?: Array<Pick<SavedWorkflow, 'id' | 'name'>>
  currentWorkflowId?: string
  onUpdate: (config: Record<string, unknown>) => void
}) {
  const { t } = useT()
  const patch = (next: Record<string, unknown>) => onUpdate({ ...config, ...next })
  const replaceKeys = (keys: string[], next: Record<string, unknown>) => {
    const updated: Record<string, unknown> = { ...config }
    for (const key of keys) delete updated[key]
    onUpdate({ ...updated, ...next })
  }

  if (type === 'http') {
    return <HttpConfigEditor nodeId={nodeId} config={config} onUpdate={onUpdate} />
  }

  if (type === 'ai') {
    return <AiConfigEditor nodeId={nodeId} config={config} onUpdate={onUpdate} />
  }

  if (type === 'tool') {
    return <ToolConfigEditor nodeId={nodeId} config={config} tools={tools} onUpdate={onUpdate} />
  }

  if (type === 'agent' || type === 'multi_agent') {
    const isTeam = type === 'multi_agent'
    return (
      <section className="quick-config">
        <div className="section-kicker">{t('rightPanel.quickConfig.kicker')}</div>
        <TextareaConfigField scope={nodeId} label={isTeam ? t('rightPanel.quickConfig.teamGoal') : t('rightPanel.quickConfig.agentGoal')} value={readConfigString(config, 'goal')} onChange={value => patch({ goal: value })} />
        <FormField id={fieldId(nodeId, 'planner')} label={t('rightPanel.quickConfig.planner')}>
          {controlProps => (
            <select {...controlProps} value={readConfigString(config, 'planner') || 'rules'} onChange={event => patch({ planner: event.target.value })}>
              <option value="rules">{t('rightPanel.quickConfig.plannerRules')}</option>
              <option value="ai">{t('rightPanel.quickConfig.plannerAi')}</option>
            </select>
          )}
        </FormField>
        {isTeam && (
          <FormField id={fieldId(nodeId, 'team mode')} label={t('rightPanel.quickConfig.teamMode')}>
            {controlProps => (
              <select {...controlProps} value={readConfigString(config, 'mode') || 'sequential'} onChange={event => patch({ mode: event.target.value })}>
                <option value="sequential">{t('rightPanel.quickConfig.teamModeSequential')}</option>
                <option value="parallel">{t('rightPanel.quickConfig.teamModeParallel')}</option>
              </select>
            )}
          </FormField>
        )}
        {!isTeam && <TextConfigField scope={nodeId} label={t('rightPanel.quickConfig.inputValue')} value={readConfigString(config, 'value')} onChange={value => patch({ value })} />}
        <OptionalNumberConfigField
          scope={nodeId}
          label={t('rightPanel.quickConfig.maxSteps')}
          value={readConfigNumber(config, 'maxSteps')}
          min={1}
          max={50}
          placeholder={isTeam ? '2' : '3'}
          onChange={value => patch({ maxSteps: value })}
        />
        <SwitchField
          checked={config.allowWriteTools === true}
          label={t('rightPanel.quickConfig.agentWrites')}
          hint={t('rightPanel.quickConfig.agentWritesHint')}
          onChange={event => patch({ allowWriteTools: event.target.checked })}
        />
        {isTeam && (
          <SwitchField
            checked={config.reflection !== false}
            label={t('rightPanel.quickConfig.reflection')}
            onChange={event => patch({ reflection: event.target.checked })}
          />
        )}
        {!isTeam && <ResilienceFieldset nodeId={nodeId} nodeType="agent" config={config} onPatch={patch} />}
      </section>
    )
  }

  if (type === 'approval') {
    return <ApprovalConfigEditor nodeId={nodeId} config={config} onUpdate={onUpdate} />
  }

  if (type === 'human_form') {
    return <HumanFormConfigEditor nodeId={nodeId} config={config} onUpdate={onUpdate} />
  }

  if (type === 'condition') {
    return (
      <BranchRuleEditor
        id={`${nodeId}-branch-rule`}
        label={t('rightPanel.quickConfig.branchExpression')}
        value={readConfigString(config, 'expression')}
        onChange={value => patch({ expression: value })}
        nodes={workflowNodes}
        edges={workflowEdges}
        targetNodeId={nodeId}
        mode="node"
        workflowInputs={workflowInputs}
      />
    )
  }

  if (type === 'subworkflow') {
    const selectedWorkflowId = readConfigString(config, 'workflowId')
    const choices = workflows.filter(workflow => workflow.id !== currentWorkflowId)
    const workflowId = fieldId(nodeId, 'subworkflow workflow')
    const workflowListId = `${workflowId}-choices`
    const isSelfReference = Boolean(selectedWorkflowId && currentWorkflowId && selectedWorkflowId === currentWorkflowId)
    return (
      <section className="quick-config">
        <div className="section-kicker">{t('rightPanel.quickConfig.kicker')}</div>
        <FormField
          id={workflowId}
          label={t('rightPanel.quickConfig.workflowId')}
          error={isSelfReference ? t('rightPanel.quickConfig.subworkflowSelfReference') : undefined}
          hint={!isSelfReference
            ? choices.length > 0
              ? t('rightPanel.quickConfig.subworkflowHelper')
              : t('rightPanel.quickConfig.noSubworkflowChoices')
            : undefined}
        >
          {controlProps => (
            <input
              {...controlProps}
              list={workflowListId}
              value={selectedWorkflowId}
              placeholder={t('rightPanel.quickConfig.pickWorkflow')}
              autoComplete="off"
              onChange={event => replaceKeys(['workflowId', 'version'], { workflowId: event.target.value })}
            />
          )}
        </FormField>
          <datalist id={workflowListId}>
            {choices.map(workflow => (
              <option
                key={workflow.id}
                value={workflow.id}
                label={t('rightPanel.quickConfig.workflowOption', { name: workflow.name, id: workflow.id })}
              />
            ))}
          </datalist>
        <SubworkflowVersionField
          nodeId={nodeId}
          value={config.version}
          onChange={version => {
            if (version === undefined) replaceKeys(['version'], {})
            else patch({ version })
          }}
        />
        <JsonConfigField scope={nodeId} label={t('rightPanel.quickConfig.overrideInput')} value={asJsonObject(config.input)} onChange={value => patch({ input: value })} />
      </section>
    )
  }

  if (type === 'wait_until') {
    return <WaitUntilConfigEditor nodeId={nodeId} config={config} onUpdate={onUpdate} />
  }

  if (type === 'loop') {
    const mode = config.mode === 'for_each' ? 'for_each' : 'map'
    const modeId = fieldId(nodeId, 'loop mode')
    const failureBudgetMode = typeof config.toleratedFailurePercentage === 'number' ? 'percentage' : 'count'
    const failureBudgetModeId = fieldId(nodeId, 'loop failure budget mode')
    const selectedTool = readConfigString(config, 'tool')
    const selectedToolSchema = tools.find(tool => tool.name === selectedTool)
    return (
      <section className="quick-config" data-testid="loop-config">
        <div className="section-kicker">{t('rightPanel.quickConfig.kicker')}</div>
        <FormField id={modeId} label={t('rightPanel.quickConfig.loopMode')}>
          {controlProps => (
            <select
              {...controlProps}
              value={mode}
              onChange={event => {
                if (event.target.value === 'for_each') {
                  patch({
                    mode: 'for_each',
                    tool: readConfigString(config, 'tool') || 'text.uppercase',
                    input: config.input ?? { value: '{{item}}' },
                    concurrency: readConfigNumber(config, 'concurrency') ?? LOOP_DEFAULT_CONCURRENCY,
                    ...(readConfigNumber(config, 'toleratedFailureCount') === null
                      && readConfigNumber(config, 'toleratedFailurePercentage') === null
                      ? { toleratedFailureCount: 0 }
                      : {}),
                  })
                } else {
                  patch({
                    mode: 'map',
                    mapping: config.mapping ?? { value: '{{item}}', index: '{{index}}' },
                  })
                }
              }}
            >
              <option value="map">{t('rightPanel.quickConfig.loopModeMap')}</option>
              <option value="for_each">{t('rightPanel.quickConfig.loopModeForEach')}</option>
            </select>
          )}
        </FormField>
        <TextConfigField scope={nodeId} label={t('rightPanel.quickConfig.items')} value={readConfigString(config, 'items')} onChange={value => patch({ items: value })} />
        {mode === 'map' ? (
          <JsonConfigField scope={nodeId} label={t('rightPanel.quickConfig.itemMapping')} value={asJsonObject(config.mapping)} onChange={value => patch({ mapping: value })} />
        ) : (
          <div data-testid="loop-for-each-config">
            <ToolPicker
              nodeId={`${nodeId}-loop`}
              selectedTool={selectedTool}
              tools={tools}
              onChange={(tool, input) => patch({ tool, input })}
            />
            <ToolInputEditor
              scope={`${nodeId}-loop`}
              tool={selectedToolSchema}
              input={config.input}
              rawLabel={t('rightPanel.quickConfig.loopToolInput')}
              onChange={input => patch({ input })}
            />
            <OptionalNumberConfigField
              scope={nodeId}
              label={t('rightPanel.quickConfig.loopConcurrency')}
              value={readConfigNumber(config, 'concurrency')}
              min={1}
              max={LOOP_MAX_CONCURRENCY}
              placeholder={String(LOOP_DEFAULT_CONCURRENCY)}
              onChange={value => patch({ concurrency: value ?? LOOP_DEFAULT_CONCURRENCY })}
            />
            <FormField id={failureBudgetModeId} label={t('rightPanel.quickConfig.loopFailureBudget')}>
              {controlProps => (
                <select
                  {...controlProps}
                  value={failureBudgetMode}
                  onChange={event => {
                    if (event.target.value === 'percentage') {
                      replaceKeys(['toleratedFailureCount', 'toleratedFailurePercentage'], { toleratedFailurePercentage: 0 })
                    } else {
                      replaceKeys(['toleratedFailureCount', 'toleratedFailurePercentage'], { toleratedFailureCount: 0 })
                    }
                  }}
                >
                  <option value="count">{t('rightPanel.quickConfig.loopFailureBudgetCount')}</option>
                  <option value="percentage">{t('rightPanel.quickConfig.loopFailureBudgetPercentage')}</option>
                </select>
              )}
            </FormField>
            {failureBudgetMode === 'percentage' ? (
              <OptionalNumberConfigField
                scope={nodeId}
                label={t('rightPanel.quickConfig.loopFailurePercentage')}
                value={readConfigNumber(config, 'toleratedFailurePercentage')}
                min={0}
                max={100}
                step="any"
                placeholder="0"
                onChange={value => patch({ toleratedFailurePercentage: value ?? 0 })}
              />
            ) : (
              <OptionalNumberConfigField
                scope={nodeId}
                label={t('rightPanel.quickConfig.loopFailureCount')}
                value={readConfigNumber(config, 'toleratedFailureCount')}
                min={0}
                max={1000}
                placeholder="0"
                onChange={value => patch({ toleratedFailureCount: value ?? 0 })}
              />
            )}
            <p className="helper-text" data-testid="loop-for-each-helper">
              <Trans i18nKey="rightPanel.quickConfig.loopForEachHelper" components={{ code: <code /> }} />
            </p>
          </div>
        )}
      </section>
    )
  }

  if (type === 'transform') {
    return (
      <section className="quick-config">
        <div className="section-kicker">{t('rightPanel.quickConfig.kicker')}</div>
        <JsonConfigField scope={nodeId} label={t('rightPanel.quickConfig.fieldMapping')} value={asJsonObject(config.mapping)} onChange={value => patch({ mapping: value })} />
      </section>
    )
  }

  if (type === 'router' || type === 'router_llm') {
    return (
      <section className="quick-config">
        <div className="section-kicker">{t('rightPanel.quickConfig.kicker')}</div>
        <JsonConfigField scope={nodeId} label={t('rightPanel.quickConfig.candidates')} value={Array.isArray(config.candidates) ? config.candidates : []} onChange={value => patch({ candidates: value })} />
      </section>
    )
  }

  if (type === 'parallel_fork') {
    return (
      <section className="quick-config">
        <div className="section-kicker">{t('rightPanel.quickConfig.kicker')}</div>
        <JsonConfigField
          scope={nodeId}
          label={t('rightPanel.quickConfig.branches')}
          value={Array.isArray(config.branches) ? config.branches : []}
          onChange={value => patch({ branches: value })}
        />
        <p className="helper-text">
          <Trans i18nKey="rightPanel.quickConfig.branchesHelper" components={{ code: <code /> }} />
        </p>
      </section>
    )
  }

  if (type === 'join') {
    return (
      <section className="quick-config">
        <div className="section-kicker">{t('rightPanel.quickConfig.kicker')}</div>
        <JsonConfigField
          scope={nodeId}
          label={t('rightPanel.quickConfig.branchSources')}
          value={asJsonObject(config.sources)}
          onChange={value => patch({ sources: value })}
        />
        <p className="helper-text">
          <Trans i18nKey="rightPanel.quickConfig.branchSourcesHelper" components={{ code: <code /> }} />
        </p>
      </section>
    )
  }

  if (type === 'mcp_tool') {
    return (
      <>
        <McpToolConfigField
          scope={nodeId}
          config={config}
          onPatch={(next) => patch(next)}
        />
        <ResilienceFieldset nodeId={nodeId} nodeType="mcp_tool" config={config} onPatch={patch} />
      </>
    )
  }

  if (type === 'schedule') {
    return <ScheduleConfigEditor nodeId={nodeId} config={config} onUpdate={onUpdate} />
  }

  if (type === 'webhook_received') {
    return (
      <WebhookReceivedConfigEditor
        nodeId={nodeId}
        config={config}
        currentWorkflowId={currentWorkflowId}
        patch={patch}
        replaceKeys={replaceKeys}
      />
    )
  }

  if (type === 'email_received') {
    const dkimRequired = config.dkimRequired !== false
    return (
      <section className="quick-config">
        <div className="section-kicker">{t('rightPanel.quickConfig.kicker')}</div>
        <TextConfigField
          scope={nodeId}
          label={t('rightPanel.quickConfig.emailAliasKey')}
          value={readConfigString(config, 'aliasKey')}
          onChange={value => patch({ aliasKey: value })}
        />
        <SwitchField
          id={fieldId(nodeId, 'DkimRequired')}
          checked={dkimRequired}
          label={t('rightPanel.quickConfig.emailDkimRequired')}
          onChange={event => patch({ dkimRequired: event.target.checked })}
        />
        <p className="helper-text">{t('rightPanel.quickConfig.emailReceivedHelper')}</p>
      </section>
    )
  }

  if (type === 'file_dropped') {
    return (
      <section className="quick-config">
        <div className="section-kicker">{t('rightPanel.quickConfig.kicker')}</div>
        <TextConfigField
          scope={nodeId}
          label={t('rightPanel.quickConfig.fileBucket')}
          value={readConfigString(config, 'bucket')}
          onChange={value => patch({ bucket: value })}
        />
        <TextConfigField
          scope={nodeId}
          label={t('rightPanel.quickConfig.filePrefix')}
          value={readConfigString(config, 'prefix')}
          onChange={value => patch({ prefix: value })}
        />
        <p className="helper-text">{t('rightPanel.quickConfig.fileDroppedHelper')}</p>
      </section>
    )
  }

  if (type === 'mcp_server_event') {
    return (
      <section className="quick-config">
        <div className="section-kicker">{t('rightPanel.quickConfig.kicker')}</div>
        <TextConfigField
          scope={nodeId}
          label={t('rightPanel.quickConfig.mcpEventConnectionAlias')}
          value={readConfigString(config, 'connectionAlias')}
          onChange={value => patch({ connectionAlias: value })}
        />
        <TextConfigField
          scope={nodeId}
          label={t('rightPanel.quickConfig.mcpEventResourceUri')}
          value={readConfigString(config, 'resourceUri')}
          onChange={value => patch({ resourceUri: value })}
        />
        <p className="helper-text">{t('rightPanel.quickConfig.mcpServerEventHelper')}</p>
      </section>
    )
  }

  if (type === 'pagerduty_incident') {
    const callbackUrl = currentWorkflowId
      ? publicApiUrl(`/webhooks/pagerduty/${encodeURIComponent(currentWorkflowId)}/${encodeURIComponent(nodeId)}`)
      : ''
    return (
      <section className="quick-config">
        <div className="section-kicker">{t('rightPanel.quickConfig.kicker')}</div>
        <TextConfigField
          scope={nodeId}
          label={t('rightPanel.quickConfig.pagerdutyWebhookCredential')}
          value={readConfigString(config, 'webhookCredential')}
          onChange={value => patch({ webhookCredential: value })}
        />
        <OptionalNumberConfigField
          scope={nodeId}
          label={t('rightPanel.quickConfig.pagerdutyRateLimit')}
          value={readConfigNumber(config, 'rateLimitPerMin')}
          min={1}
          max={10_000}
          onChange={value => patch({ rateLimitPerMin: value })}
        />
        <FormField id={fieldId(nodeId, 'PagerDuty callback')} label={t('rightPanel.quickConfig.pagerdutyCallback')}>
          {controlProps => (
            <input
              {...controlProps}
              className="mono"
              readOnly
              value={callbackUrl}
              placeholder={t('rightPanel.quickConfig.pagerdutyCallbackUnavailable')}
            />
          )}
        </FormField>
        <p className="helper-text">{t('rightPanel.quickConfig.pagerdutyIncidentHelper')}</p>
      </section>
    )
  }

  return (
    <section className="quick-config">
      <div className="section-kicker">{t('rightPanel.quickConfig.kicker')}</div>
      <p className="empty-state">{t('rightPanel.quickConfig.noSetup')}</p>
    </section>
  )
}
