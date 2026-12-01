import { memo, type ReactNode } from 'react'
import { useT } from '../i18n'
import './ExactCall.css'

/** A tool call exactly as it will run, in mono on navy, with hidden values marked where they sit. */
export const ExactCall = memo(function ExactCall({ tool, params, masked, label, testId }: {
  tool: string
  params: unknown
  masked: readonly string[]
  /** The accessible name; "The exact call" when the surface has no heading of its own. */
  label?: string
  testId?: string
}) {
  const { t } = useT()
  const hidden = new Set(masked)
  return (
    <pre className="we-exact-call we-machine-text" aria-label={label ?? t('home.detail.call.title')} data-testid={testId}>
      {tool} {renderJson(params, '', 0, hidden, t('runDecision.hiddenValue'))}
    </pre>
  )
})

function renderJson(value: unknown, path: string, depth: number, hidden: ReadonlySet<string>, hiddenLabel: string): ReactNode {
  if (hidden.has(path)) {
    return <span className="we-exact-call__mask" title={hiddenLabel} data-testid="tool-approval-mask">{JSON.stringify(value)}</span>
  }
  const pad = '  '.repeat(depth + 1)
  const close = '  '.repeat(depth)
  if (Array.isArray(value)) {
    if (value.length === 0) return '[]'
    return ['[\n', ...value.flatMap((item, index) => [
      pad, <span key={index}>{renderJson(item, `${path}[${index}]`, depth + 1, hidden, hiddenLabel)}</span>, index < value.length - 1 ? ',\n' : '\n',
    ]), `${close}]`]
  }
  if (value && typeof value === 'object') {
    const entries = Object.entries(value)
    if (entries.length === 0) return '{}'
    return ['{\n', ...entries.flatMap(([key, item], index) => [
      `${pad}${JSON.stringify(key)}: `,
      <span key={key}>{renderJson(item, path ? `${path}.${key}` : key, depth + 1, hidden, hiddenLabel)}</span>,
      index < entries.length - 1 ? ',\n' : '\n',
    ]), `${close}}`]
  }
  return JSON.stringify(value) ?? 'null'
}
