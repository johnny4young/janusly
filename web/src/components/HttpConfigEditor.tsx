import { ChevronDown } from 'lucide-react'
import { useEffect, useState } from 'react'

import { api } from '../api'
import { Trans, useT } from '../i18n'
import type { JsonObject } from '../types'
import { ResilienceFieldset } from './ResilienceFieldset'
import {
  fieldId,
  OptionalJsonConfigField,
  OptionalNumberConfigField,
  readConfigNumber,
  readConfigString,
} from './quick-config-fields'
import { FormDisclosure, FormField } from './ui/Form'

const HTTP_METHODS = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD', 'OPTIONS'] as const
const METHODS_WITH_BODY = new Set<string>(['POST', 'PUT', 'PATCH', 'DELETE', 'OPTIONS'])
const HTTP_AUTH_CREDENTIAL_KINDS = new Set(['http_credential', 'template_secret'])

type VaultCredentialOption = { name: string; kind: string }

function parseAllowedHostsInput(raw: string): string[] {
  return raw
    .split(',')
    .map(item => item.trim().toLowerCase())
    .filter(Boolean)
}

function configuredOptionCount(config: JsonObject): number {
  return [
    config.headers !== undefined,
    config.bodyMode === 'stream',
    typeof config.streamPreviewBytes === 'number',
  ].filter(Boolean).length
}

export function HttpConfigEditor({
  nodeId,
  config,
  onUpdate,
}: {
  nodeId: string
  config: JsonObject
  onUpdate: (config: Record<string, unknown>) => void
}) {
  const { t } = useT()
  const method = HTTP_METHODS.includes(config.method as typeof HTTP_METHODS[number])
    ? config.method as typeof HTTP_METHODS[number]
    : 'GET'
  const responseMode = config.bodyMode === 'stream' ? 'stream' : 'buffer'
  const bodySupported = METHODS_WITH_BODY.has(method)
  const bodyConfigured = config.body !== undefined
  const optionCount = configuredOptionCount(config)
  const [optionsOpen, setOptionsOpen] = useState(optionCount > 0)
  const patch = (next: Record<string, unknown>) => onUpdate({ ...config, ...next })
  const replaceKeys = (keys: string[], next: Record<string, unknown>) => {
    const updated: Record<string, unknown> = { ...config }
    for (const key of keys) delete updated[key]
    onUpdate({ ...updated, ...next })
  }
  const methodId = fieldId(nodeId, 'http method')
  const urlId = fieldId(nodeId, 'request url')
  const bodyHelperId = `${fieldId(nodeId, 'request body')}-helper`

  const authObj: JsonObject = config.auth && typeof config.auth === 'object' && !Array.isArray(config.auth)
    ? (config.auth as JsonObject)
    : {}
  const authMode = authObj.type === 'bearer' || authObj.type === 'api_key_header' ? authObj.type : 'none'
  const authCredential = readConfigString(authObj, 'credential')
  const authHeaderName = readConfigString(authObj, 'headerName')
  const authAllowedHosts = Array.isArray(authObj.allowedHosts)
    ? authObj.allowedHosts.filter((item): item is string => typeof item === 'string').join(', ')
    : ''
  const [renderedNodeId, setRenderedNodeId] = useState(nodeId)
  const [renderedAllowedHosts, setRenderedAllowedHosts] = useState(authAllowedHosts)
  const [hostsDraft, setHostsDraft] = useState(authAllowedHosts)
  const [editingHosts, setEditingHosts] = useState(false)
  if (renderedNodeId !== nodeId) {
    setRenderedNodeId(nodeId)
    setRenderedAllowedHosts(authAllowedHosts)
    setHostsDraft(authAllowedHosts)
    setEditingHosts(false)
  } else if (!editingHosts && renderedAllowedHosts !== authAllowedHosts) {
    setRenderedAllowedHosts(authAllowedHosts)
    setHostsDraft(authAllowedHosts)
  }
  const [vaultCreds, setVaultCreds] = useState<VaultCredentialOption[] | null>(null)

  useEffect(() => {
    if (authMode === 'none') return
    let cancelled = false
    api('/credentials')
      .then((rows) => {
        if (cancelled || !Array.isArray(rows)) return
        const eligible = rows
          .filter((row): row is VaultCredentialOption => (
            Boolean(row) && typeof row === 'object'
            && typeof (row as Record<string, unknown>).name === 'string'
            && typeof (row as Record<string, unknown>).kind === 'string'
            && HTTP_AUTH_CREDENTIAL_KINDS.has((row as Record<string, unknown>).kind as string)
          ))
          .map(row => ({ name: row.name, kind: row.kind }))
          .sort((a, b) => a.name.localeCompare(b.name))
        setVaultCreds(eligible)
      })
      .catch(() => {
        if (!cancelled) setVaultCreds([])
      })
    return () => { cancelled = true }
  }, [authMode])

  const patchAuth = (next: Record<string, unknown>) => {
    const merged: Record<string, unknown> = { ...authObj, ...next }
    if (Array.isArray(merged.allowedHosts) && merged.allowedHosts.length === 0) delete merged.allowedHosts
    if (merged.type !== 'api_key_header') delete merged.headerName
    patch({ auth: merged })
  }

  return (
    <section className="quick-config" data-testid="http-config">
      <div className="section-kicker">{t('rightPanel.quickConfig.kicker')}</div>
      <div className="we-http-request-row">
        <FormField className="we-http-request-row__method" id={methodId} label={t('rightPanel.resilience.httpMethod')}>
          {controlProps => (
            <select
              {...controlProps}
              value={method}
              onChange={(event) => patch({ method: event.target.value })}
            >
              {HTTP_METHODS.map((option) => <option key={option} value={option}>{option}</option>)}
            </select>
          )}
        </FormField>
        <FormField className="we-http-request-row__url" id={urlId} label={t('rightPanel.quickConfig.requestUrl')}>
          {controlProps => (
            <input
              {...controlProps}
              type="url"
              inputMode="url"
              value={readConfigString(config, 'url')}
              placeholder="https://api.example.com"
              onChange={(event) => patch({ url: event.target.value })}
            />
          )}
        </FormField>
      </div>

      <FormField id={fieldId(nodeId, 'http auth')} label={t('rightPanel.quickConfig.httpAuth')}>
        {controlProps => (
          <select
            {...controlProps}
            data-testid="http-auth-type"
            value={authMode}
            onChange={(event) => {
              const nextType = event.target.value
              if (nextType === 'none') {
                setHostsDraft('')
                setEditingHosts(false)
                replaceKeys(['auth'], {})
                return
              }
              patchAuth({
                type: nextType,
                credential: authCredential,
                ...(nextType === 'api_key_header' ? { headerName: authHeaderName || 'X-API-Key' } : {}),
              })
            }}
          >
            <option value="none">{t('rightPanel.quickConfig.httpAuthNone')}</option>
            <option value="bearer">{t('rightPanel.quickConfig.httpAuthBearer')}</option>
            <option value="api_key_header">{t('rightPanel.quickConfig.httpAuthApiKey')}</option>
          </select>
        )}
      </FormField>

      {authMode !== 'none' && (
        <>
          <FormField id={fieldId(nodeId, 'http auth credential')} label={t('rightPanel.quickConfig.httpAuthCredential')}>
            {controlProps => (
              <select
                {...controlProps}
                data-testid="http-auth-credential"
                value={authCredential}
                onChange={(event) => patchAuth({ credential: event.target.value })}
              >
                <option value="">{t('rightPanel.quickConfig.httpAuthCredentialPick')}</option>
                {authCredential && !(vaultCreds ?? []).some(item => item.name === authCredential) && (
                  <option value={authCredential}>{authCredential}</option>
                )}
                {(vaultCreds ?? []).map(item => (
                  <option key={item.name} value={item.name}>{`${item.name} (${item.kind})`}</option>
                ))}
              </select>
            )}
          </FormField>
          {vaultCreds !== null && vaultCreds.length === 0 && (
            <p className="helper-text">{t('rightPanel.quickConfig.httpAuthCredentialEmpty')}</p>
          )}
          {authMode === 'api_key_header' && (
            <FormField id={fieldId(nodeId, 'http auth header')} label={t('rightPanel.quickConfig.httpAuthHeaderName')}>
              {controlProps => (
                <input
                  {...controlProps}
                  data-testid="http-auth-header-name"
                  value={authHeaderName}
                  placeholder="X-API-Key"
                  onChange={(event) => patchAuth({ headerName: event.target.value })}
                />
              )}
            </FormField>
          )}
          <FormField id={fieldId(nodeId, 'http auth hosts')} label={t('rightPanel.quickConfig.httpAuthAllowedHosts')}>
            {controlProps => (
              <input
                {...controlProps}
                data-testid="http-auth-allowed-hosts"
                value={hostsDraft}
                placeholder={t('rightPanel.quickConfig.httpAuthAllowedHostsPlaceholder')}
                onFocus={() => setEditingHosts(true)}
                onChange={(event) => {
                  const nextText = event.target.value
                  setHostsDraft(nextText)
                  patchAuth({ allowedHosts: parseAllowedHostsInput(nextText) })
                }}
                onBlur={() => {
                  setEditingHosts(false)
                  setHostsDraft(authAllowedHosts)
                }}
              />
            )}
          </FormField>
        </>
      )}

      {(bodySupported || bodyConfigured) && (
        <>
          <OptionalJsonConfigField
            scope={nodeId}
            label={t('rightPanel.quickConfig.requestBody')}
            value={config.body}
            describedBy={bodyHelperId}
            placeholder={t('rightPanel.quickConfig.requestBodyPlaceholder')}
            onChange={(body) => {
              if (body === undefined) replaceKeys(['body'], {})
              else patch({ body })
            }}
          />
          <p
            id={bodyHelperId}
            className={bodySupported ? 'helper-text' : 'helper-text helper-text--error'}
          >
            {t(bodySupported
              ? 'rightPanel.quickConfig.requestBodyHelper'
              : 'rightPanel.quickConfig.requestBodyUnsupported')}
          </p>
        </>
      )}

      <FormDisclosure
        data-testid="http-options"
        open={optionsOpen}
        onToggle={(event) => setOptionsOpen(event.currentTarget.open)}
        summary={(
          <span className="ui-config-disclosure-summary">
            <span>
              <strong>{t('rightPanel.quickConfig.requestOptions')}</strong>
              <small>{optionCount > 0
                ? t('rightPanel.quickConfig.configuredOptions', { count: optionCount })
                : t('rightPanel.quickConfig.defaultOptions')}</small>
            </span>
            <ChevronDown size={15} aria-hidden="true" />
          </span>
        )}
      >
          <OptionalJsonConfigField
            scope={nodeId}
            label={t('rightPanel.resilience.headers')}
            value={config.headers}
            placeholder={t('rightPanel.quickConfig.headersPlaceholder')}
            onChange={(headers) => {
              if (headers === undefined) replaceKeys(['headers'], {})
              else patch({ headers })
            }}
          />
          <FormField id={fieldId(nodeId, 'response mode')} label={t('rightPanel.quickConfig.responseMode')}>
            {controlProps => (
              <select
                {...controlProps}
                value={responseMode}
                onChange={(event) => {
                  if (event.target.value === 'stream') patch({ bodyMode: 'stream' })
                  else replaceKeys(['bodyMode', 'streamPreviewBytes'], {})
                }}
              >
                <option value="buffer">{t('rightPanel.quickConfig.responseBuffered')}</option>
                <option value="stream">{t('rightPanel.quickConfig.responseStream')}</option>
              </select>
            )}
          </FormField>
          {responseMode === 'stream' && (
            <OptionalNumberConfigField
              scope={nodeId}
              label={t('rightPanel.quickConfig.streamPreviewBytes')}
              value={readConfigNumber(config, 'streamPreviewBytes')}
              min={1_024}
              max={1_048_576}
              placeholder="65536"
              onChange={(streamPreviewBytes) => {
                if (streamPreviewBytes === undefined) replaceKeys(['streamPreviewBytes'], {})
                else patch({ streamPreviewBytes })
              }}
            />
          )}
          <p className="helper-text">
            {t(responseMode === 'stream'
              ? 'rightPanel.quickConfig.responseStreamHelper'
              : 'rightPanel.quickConfig.responseBufferedHelper')}
          </p>
      </FormDisclosure>

      <p className="helper-text" data-testid="http-json-contract-helper">
        <Trans i18nKey="rightPanel.quickConfig.httpJsonHelper" components={{ code: <code /> }} />
      </p>
      <ResilienceFieldset nodeId={nodeId} nodeType="http" config={config} onPatch={patch} />
    </section>
  )
}
