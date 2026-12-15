import { act, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { api } from '../api'
import { initI18n } from '../i18n'
import type { ToolSchema } from '../types'

vi.mock('../api', () => {
  const module = ({
  api: vi.fn(),
  publicApiUrl: (path: string) => `http://localhost:7311${path}`,
})
  return {
    ...module,
    // Typed reads route through contractApi; delegate to the same mock so the
    // path-keyed expectations below keep working.
    contractApi: (_operation: string, path: string, _request: unknown, options?: RequestInit) =>
      options === undefined ? module.api(path) : module.api(path, options),
  }
})
vi.mock('./McpToolConfigField', () => ({
  McpToolConfigField: () => <section data-testid="mcp-tool-config" />,
}))
const replayPanelMounts = vi.hoisted(() => [] as string[])
vi.mock('./TriggerEventReplayPanel', async () => {
  const { useState } = await import('react')
  return {
    TriggerEventReplayPanel: ({ nodeId }: { nodeId: string }) => {
      useState(() => replayPanelMounts.push(nodeId))
      return null
    },
  }
})

import { QuickConfigEditor } from './QuickConfigEditor'

const emptyWorkflowGraph = { workflowNodes: [], workflowEdges: [] }

beforeEach(() => {
  initI18n('en')
  vi.mocked(api).mockReset()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('<QuickConfigEditor /> governed agent writes', () => {
  it.each(['agent', 'multi_agent'] as const)('keeps %s writes off by default and preserves sibling config when enabled', (type) => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId={`${type}-step`}
        type={type}
        config={{ goal: 'Inspect the incident', marker: 'preserve-me' }}
        tools={[]}
        onUpdate={onUpdate}
      />,
    )

    const toggle = screen.getByRole('checkbox', { name: 'Agent writes' })
    expect(toggle).not.toBeChecked()
    expect(screen.getByText(/human approval on all paths/)).toBeVisible()
    fireEvent.click(toggle)

    expect(onUpdate).toHaveBeenLastCalledWith({
      goal: 'Inspect the incident',
      marker: 'preserve-me',
      allowWriteTools: true,
    })
  })

  it('localizes the authority boundary instead of presenting a generic write toggle', () => {
    initI18n('es')
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="agent-step"
        type="agent"
        config={{ allowWriteTools: true }}
        tools={[]}
        onUpdate={vi.fn()}
      />,
    )

    expect(screen.getByRole('checkbox', { name: 'Escrituras del agente' })).toBeChecked()
    expect(screen.getByText(/aprobación humana en cada ruta/)).toBeVisible()
  })

  it('shows each runtime default without persisting an implicit maxSteps value', () => {
    const onUpdate = vi.fn()
    const { rerender } = render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="agent-step"
        type="agent"
        config={{}}
        tools={[]}
        onUpdate={onUpdate}
      />,
    )

    expect(screen.getByRole('spinbutton', { name: 'Max steps' })).toHaveAttribute('placeholder', '3')

    rerender(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="team-step"
        type="multi_agent"
        config={{}}
        tools={[]}
        onUpdate={onUpdate}
      />,
    )
    expect(screen.getByRole('spinbutton', { name: 'Max steps' })).toHaveAttribute('placeholder', '2')
    expect(onUpdate).not.toHaveBeenCalled()
  })

  it('clamps max steps to the runtime contract before updating the draft', () => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="agent-step"
        type="agent"
        config={{ maxSteps: 3 }}
        tools={[]}
        onUpdate={onUpdate}
      />,
    )

    const maxSteps = screen.getByRole('spinbutton', { name: 'Max steps' })
    fireEvent.change(maxSteps, { target: { value: '51' } })
    fireEvent.blur(maxSteps)
    expect(onUpdate).toHaveBeenLastCalledWith({ maxSteps: 50 })
  })
})

describe('<QuickConfigEditor /> resilience wiring', () => {
  it.each(['http', 'tool', 'agent', 'mcp_tool'] as const)('mounts resilience controls for %s nodes', (type) => {
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="external-step"
        type={type}
        config={type === 'http' ? { url: 'https://api.example.com' } : {}}
        tools={[]}
        onUpdate={vi.fn()}
      />,
    )

    expect(screen.getByTestId('resilience-fieldset')).toBeInTheDocument()
  })

  it('routes condition nodes through the guided branch-rule editor', () => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        nodeId="gate"
        type="condition"
        config={{ expression: 'context.fetch.output.ok === true' }}
        tools={[]}
        workflowNodes={[
          { id: 'fetch', position: { x: 0, y: 0 }, data: { label: 'Fetch order', type: 'http', config: {} } },
          { id: 'gate', position: { x: 100, y: 0 }, data: { label: 'Check order', type: 'condition', config: {} } },
        ]}
        workflowEdges={[{ id: 'fetch-gate', source: 'fetch', target: 'gate', data: {} }]}
        onUpdate={onUpdate}
      />,
    )

    expect(screen.getByLabelText('Run rule')).toBeVisible()
    fireEvent.change(screen.getByLabelText('Condition'), { target: { value: '!==' } })
    expect(onUpdate).toHaveBeenLastCalledWith({
      expression: 'context.fetch.output.ok !== true',
    })
  })

  it('merges a resilience edit into the current node config', () => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="external-step"
        type="http"
        config={{ url: 'https://api.example.com' }}
        tools={[]}
        onUpdate={onUpdate}
      />,
    )

    fireEvent.click(screen.getByTestId('resilience-disclosure').querySelector('summary')!)
    const retryAttempts = screen.getByLabelText('Retry attempts')
    fireEvent.change(retryAttempts, { target: { value: '3' } })
    fireEvent.blur(retryAttempts)

    expect(onUpdate).toHaveBeenLastCalledWith({
      url: 'https://api.example.com',
      retry: { maxAttempts: 3 },
    })
  })

  it('explains the buffered JSON output contract and localizes tool descriptions', () => {
    const view = render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="fetch"
        type="http"
        config={{ url: 'https://api.example.com' }}
        tools={[]}
        onUpdate={vi.fn()}
      />,
    )
    expect(screen.getByText(/JSON responses up to 64 KiB/)).toHaveTextContent('output.jsonParseSkipped')
    expect(screen.getByTestId('http-json-contract-helper')).toBeVisible()

    initI18n('es')
    view.rerender(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="parse"
        type="tool"
        config={{ tool: 'json.parse', input: { value: '{}' } }}
        tools={[{
          name: 'json.parse',
          description: 'Parse a JSON string into its native object, array, or primitive value.',
          descriptionCode: 'json-parse',
          required: ['value'],
          inputFields: [{ name: 'value', kind: 'string', required: true }],
          writeSide: false,
        }]}
        onUpdate={vi.fn()}
      />,
    )
    expect(screen.getByText('Interpreta una cadena JSON como su objeto, arreglo o valor primitivo nativo.')).toBeInTheDocument()
  })

  it('authors a complete HTTP request without advanced JSON', () => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="create-order"
        type="http"
        config={{
          method: 'POST',
          url: 'https://api.example.com/orders',
        }}
        tools={[]}
        onUpdate={onUpdate}
      />,
    )

    expect(screen.getByLabelText('HTTP method')).toHaveValue('POST')
    expect(screen.getByLabelText('Request URL')).toHaveValue('https://api.example.com/orders')
    expect(screen.getByLabelText('JSON body')).toHaveValue('')

    fireEvent.change(screen.getByLabelText('JSON body'), {
      target: { value: '{\n  "orderId": "ord_42"\n}' },
    })
    fireEvent.blur(screen.getByLabelText('JSON body'))
    expect(onUpdate).toHaveBeenLastCalledWith({
      method: 'POST',
      url: 'https://api.example.com/orders',
      body: { orderId: 'ord_42' },
    })

    fireEvent.click(screen.getByText('Request & response options'))
    const headers = screen.getByLabelText('Headers (JSON)')
    fireEvent.change(headers, {
      target: { value: '{\n  "Content-Type": "application/json"\n}' },
    })
    fireEvent.blur(headers)
    expect(onUpdate).toHaveBeenLastCalledWith({
      method: 'POST',
      url: 'https://api.example.com/orders',
      headers: { 'Content-Type': 'application/json' },
    })
  })

  it('configures bounded streaming and removes stream-only keys when buffering', () => {
    const onUpdate = vi.fn()
    const view = render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="download-report"
        type="http"
        config={{
          method: 'GET',
          url: 'https://api.example.com/report.csv',
          bodyMode: 'stream',
          streamPreviewBytes: 32768,
        }}
        tools={[]}
        onUpdate={onUpdate}
      />,
    )

    expect(screen.getByTestId('http-options')).toHaveAttribute('open')
    expect(screen.getByLabelText('Response handling')).toHaveValue('stream')
    expect(screen.getByLabelText('Preview bytes')).toHaveValue(32768)

    fireEvent.change(screen.getByLabelText('Response handling'), {
      target: { value: 'buffer' },
    })
    expect(onUpdate).toHaveBeenLastCalledWith({
      method: 'GET',
      url: 'https://api.example.com/report.csv',
    })

    view.rerender(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="download-report"
        type="http"
        config={{ method: 'GET', url: 'https://api.example.com/report.csv' }}
        tools={[]}
        onUpdate={onUpdate}
      />,
    )
    expect(screen.queryByLabelText('JSON body')).toBeNull()
  })

  it('keeps malformed Spanish headers local until valid JSON is committed', () => {
    initI18n('es')
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="fetch"
        type="http"
        config={{ url: 'https://api.example.com' }}
        tools={[]}
        onUpdate={onUpdate}
      />,
    )

    fireEvent.click(screen.getByText('Opciones de petición y respuesta'))
    const headers = screen.getByLabelText('Cabeceras (JSON)')
    fireEvent.change(headers, { target: { value: '{' } })
    fireEvent.blur(headers)

    expect(screen.getByText('El valor debe ser JSON válido')).toBeInTheDocument()
    expect(onUpdate).not.toHaveBeenCalled()
  })
})

describe('<QuickConfigEditor /> bounded per-item processing', () => {
  const tools: ToolSchema[] = [{
    name: 'text.uppercase',
    description: 'Convert text to uppercase.',
    descriptionCode: 'text-uppercase',
    required: ['value'],
    inputExample: { value: 'hello' },
    inputFields: [{ name: 'value', kind: 'string', required: true }],
    writeSide: false,
  }]

  it('keeps the legacy mapping editor as the default loop mode', () => {
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="batch"
        type="loop"
        config={{ items: 'a,b', mapping: { value: '{{item}}' } }}
        tools={tools}
        onUpdate={vi.fn()}
      />,
    )

    expect(screen.getByLabelText('Processing mode')).toHaveValue('map')
    expect(screen.getByLabelText('Item mapping')).toBeInTheDocument()
    expect(screen.queryByTestId('loop-for-each-config')).not.toBeInTheDocument()
  })

  it('switches to for-each with safe defaults while preserving the map config', () => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="batch"
        type="loop"
        config={{ items: 'a,b', mapping: { value: '{{item}}' } }}
        tools={tools}
        onUpdate={onUpdate}
      />,
    )

    fireEvent.change(screen.getByLabelText('Processing mode'), { target: { value: 'for_each' } })
    expect(onUpdate).toHaveBeenLastCalledWith({
      items: 'a,b',
      mapping: { value: '{{item}}' },
      mode: 'for_each',
      tool: 'text.uppercase',
      input: { value: '{{item}}' },
      concurrency: 4,
      toleratedFailureCount: 0,
    })
  })

  it('authors tool, concurrency, and one mutually exclusive failure budget', () => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="batch"
        type="loop"
        config={{
          mode: 'for_each',
          items: '{{context.input.customers}}',
          tool: 'text.uppercase',
          input: { value: '{{item.name}}' },
          concurrency: 4,
          toleratedFailureCount: 2,
        }}
        tools={tools}
        onUpdate={onUpdate}
      />,
    )

    expect(screen.getByTestId('loop-for-each-config')).toBeVisible()
    expect(screen.getByLabelText('Tool')).toHaveValue('text.uppercase')
    expect(screen.getByLabelText('Concurrency')).toHaveValue(4)
    expect(screen.getByLabelText('Failed items allowed')).toHaveValue(2)
    expect(screen.getByText(/Processes up to 1,000 items/)).toBeVisible()

    fireEvent.change(screen.getByLabelText('Failure budget'), { target: { value: 'percentage' } })
    expect(onUpdate).toHaveBeenLastCalledWith({
      mode: 'for_each',
      items: '{{context.input.customers}}',
      tool: 'text.uppercase',
      input: { value: '{{item.name}}' },
      concurrency: 4,
      toleratedFailurePercentage: 0,
    })
  })

  it('renders the complete authoring contract in Spanish', () => {
    initI18n('es')
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="batch"
        type="loop"
        config={{ mode: 'for_each', items: 'a,b', tool: 'text.uppercase', input: { value: '{{item}}' }, concurrency: 4, toleratedFailureCount: 0 }}
        tools={tools}
        onUpdate={vi.fn()}
      />,
    )

    expect(screen.getByLabelText('Modo de procesamiento')).toHaveValue('for_each')
    expect(screen.getByLabelText('Concurrencia')).toHaveValue(4)
    expect(screen.getByText(/Procesa hasta 1.000 elementos/)).toBeVisible()
  })
})

describe('<QuickConfigEditor /> guided workflow choices', () => {
  it('selects another active workflow by name while excluding the current flow', () => {
    const onUpdate = vi.fn()
    const { container } = render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="child-flow"
        type="subworkflow"
        config={{}}
        tools={[]}
        currentWorkflowId="parent"
        workflows={[
          { id: 'parent', name: 'Parent flow' },
          { id: 'child', name: 'Child flow' },
        ]}
        onUpdate={onUpdate}
      />,
    )

    const picker = screen.getByLabelText('Workflow id') as HTMLInputElement
    const choices = container.querySelector('datalist')
    expect(choices?.querySelector('option[value="parent"]')).toBeNull()
    expect(choices?.querySelector('option[value="child"]')).toHaveAttribute('label', 'Child flow — child')
    const hintId = picker.getAttribute('aria-describedby')
    expect(hintId).toBeTruthy()
    expect(document.getElementById(hintId!)).toHaveTextContent(/active workflow/i)
    fireEvent.change(picker, { target: { value: 'child' } })
    expect(onUpdate).toHaveBeenCalledWith({ workflowId: 'child' })
  })

  it('preserves, clears, and manually replaces an id outside the bounded loaded list', () => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="child-flow"
        type="subworkflow"
        config={{ workflowId: 'legacy-child' }}
        tools={[]}
        workflows={[]}
        onUpdate={onUpdate}
      />,
    )

    const picker = screen.getByLabelText('Workflow id')
    expect(picker).toHaveValue('legacy-child')
    fireEvent.change(picker, { target: { value: '' } })
    expect(onUpdate).toHaveBeenLastCalledWith({ workflowId: '' })
    fireEvent.change(picker, { target: { value: 'unloaded-child' } })
    expect(onUpdate).toHaveBeenLastCalledWith({ workflowId: 'unloaded-child' })
  })

  it('marks a configured self-reference invalid while leaving it editable', () => {
    const onUpdate = vi.fn()
    const { container } = render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="child-flow"
        type="subworkflow"
        config={{ workflowId: 'parent' }}
        tools={[]}
        currentWorkflowId="parent"
        workflows={[
          { id: 'parent', name: 'Parent flow' },
          { id: 'child', name: 'Child flow' },
        ]}
        onUpdate={onUpdate}
      />,
    )

    const picker = screen.getByLabelText('Workflow id')
    expect(picker).toHaveValue('parent')
    expect(picker).toHaveAttribute('aria-invalid', 'true')
    const errorId = picker.getAttribute('aria-errormessage')
    expect(errorId).toBeTruthy()
    expect(document.getElementById(errorId!)).toHaveTextContent('A workflow cannot call itself directly.')
    expect(screen.getByText('A workflow cannot call itself directly. Choose another workflow or clear this field.')).toBeInTheDocument()
    expect(container.querySelector('datalist option[value="parent"]')).toBeNull()
    fireEvent.change(picker, { target: { value: '' } })
    expect(onUpdate).toHaveBeenCalledWith({ workflowId: '' })
  })

  it('pins an exact child version and clears back to latest without leaving a stale key', () => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="child-flow"
        type="subworkflow"
        config={{ workflowId: 'child', version: 2 }}
        tools={[]}
        workflows={[{ id: 'child', name: 'Child flow' }]}
        onUpdate={onUpdate}
      />,
    )

    const version = screen.getByLabelText('Version pin')
    expect(version).toHaveValue(2)
    expect(screen.getByText('Pinned to exact version v2. Clear the field to follow latest.')).toBeInTheDocument()

    fireEvent.change(version, { target: { value: '3' } })
    // Valid drafts reach the workflow store immediately so Cmd/Ctrl+S while
    // the field retains focus cannot persist the previous pin.
    expect(onUpdate).toHaveBeenLastCalledWith({ workflowId: 'child', version: 3 })

    fireEvent.change(version, { target: { value: '' } })
    expect(onUpdate).toHaveBeenLastCalledWith({ workflowId: 'child' })
  })

  it('rejects a malformed version locally and clears the pin when the child workflow changes', () => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="child-flow"
        type="subworkflow"
        config={{ workflowId: 'child-a', version: 4 }}
        tools={[]}
        workflows={[
          { id: 'child-a', name: 'Child A' },
          { id: 'child-b', name: 'Child B' },
        ]}
        onUpdate={onUpdate}
      />,
    )

    const version = screen.getByLabelText('Version pin')
    fireEvent.change(version, { target: { value: '1.5' } })
    fireEvent.blur(version)
    expect(version).toHaveAttribute('aria-invalid', 'true')
    expect(screen.getByText('Enter a whole version number between 1 and 2,147,483,647.')).toBeInTheDocument()
    expect(onUpdate).toHaveBeenLastCalledWith({ workflowId: 'child-a', version: '1.5' })

    fireEvent.change(screen.getByLabelText('Workflow id'), { target: { value: 'child-b' } })
    expect(onUpdate).toHaveBeenLastCalledWith({ workflowId: 'child-b' })
  })
})

describe('<QuickConfigEditor /> bounded waiting', () => {
  it('renders approval ownership and deadline policy without duplicating the message field', () => {
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="approval-step"
        type="approval"
        config={{
          message: 'Approve the refund',
          assignee: 'operator-1',
          decisionTimeoutMs: 600_000,
          onTimeout: 'escalate',
          escalateTo: 'operator-2',
        }}
        tools={[]}
        workflowNodes={[]}
        workflowEdges={[]}
        onUpdate={vi.fn()}
      />,
    )

    expect(screen.getAllByLabelText('Approval message')).toHaveLength(1)
    expect(screen.getByLabelText('Responsible user ID')).toHaveValue('operator-1')
    expect(screen.getByLabelText('Decision deadline')).toHaveValue('timeout')
    expect(screen.getByLabelText('Timeout (seconds)')).toHaveValue(600)
    expect(screen.getByLabelText('When the deadline passes')).toHaveValue('escalate')
    expect(screen.getByLabelText('Escalate to user ID')).toHaveValue('operator-2')
  })

  it('clears deadline-only keys while preserving approval content', () => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="approval-step"
        type="approval"
        config={{ message: 'Approve', assignee: 'operator-1', decisionTimeoutMs: 60_000, onTimeout: 'auto_reject' }}
        tools={[]}
        workflowNodes={[]}
        workflowEdges={[]}
        onUpdate={onUpdate}
      />,
    )

    fireEvent.change(screen.getByLabelText('Decision deadline'), { target: { value: 'none' } })
    expect(onUpdate).toHaveBeenLastCalledWith({ message: 'Approve', assignee: 'operator-1' })
  })

  it('renders and edits non-minute approval deadlines without changing their precision', () => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="approval-step"
        type="approval"
        config={{ decisionTimeoutMs: 90_001 }}
        tools={[]}
        workflowNodes={[]}
        workflowEdges={[]}
        onUpdate={onUpdate}
      />,
    )

    const timeout = screen.getByLabelText('Timeout (seconds)')
    expect(timeout).toHaveValue(90.001)
    fireEvent.change(timeout, { target: { value: '1.234' } })
    fireEvent.blur(timeout)
    expect(onUpdate).toHaveBeenLastCalledWith({ decisionTimeoutMs: 1_234 })
  })

  it('enables, edits, and disables approval reminders while removing both nudge keys together', () => {
    const onUpdate = vi.fn()
    const baseConfig = {
      message: 'Approve deployment',
      assignee: 'operator-1',
      decisionTimeoutMs: 3_600_000,
      onTimeout: 'fail',
    }
    const view = render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="approval-step"
        type="approval"
        config={baseConfig}
        tools={[]}
        onUpdate={onUpdate}
      />,
    )

    const toggle = screen.getByRole('checkbox', { name: 'Send reminders' })
    expect(toggle).not.toBeChecked()
    expect(screen.queryByLabelText('Reminder interval (seconds)')).toBeNull()
    expect(screen.queryByLabelText('Max reminders')).toBeNull()

    fireEvent.click(toggle)
    expect(onUpdate).toHaveBeenLastCalledWith({
      ...baseConfig,
      nudgeEveryMs: 900_000,
      maxNudges: 3,
    })

    const withNudges = { ...baseConfig, nudgeEveryMs: 900_000, maxNudges: 3 }
    view.rerender(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="approval-step"
        type="approval"
        config={withNudges}
        tools={[]}
        onUpdate={onUpdate}
      />,
    )

    const interval = screen.getByLabelText('Reminder interval (seconds)')
    const maxNudges = screen.getByLabelText('Max reminders')
    expect(interval).toHaveValue(900)
    expect(maxNudges).toHaveValue(3)

    fireEvent.change(interval, { target: { value: '300.5' } })
    fireEvent.blur(interval)
    expect(onUpdate).toHaveBeenLastCalledWith({ ...withNudges, nudgeEveryMs: 300_500 })

    expect(interval).toHaveAttribute('min', '60')
    fireEvent.change(interval, { target: { value: '1' } })
    fireEvent.blur(interval)
    expect(interval).toHaveValue(60)
    expect(onUpdate).toHaveBeenLastCalledWith({ ...withNudges, nudgeEveryMs: 60_000 })

    fireEvent.change(maxNudges, { target: { value: '25' } })
    fireEvent.blur(maxNudges)
    expect(onUpdate).toHaveBeenLastCalledWith({ ...withNudges, maxNudges: 20 })

    const callsBeforeBlank = onUpdate.mock.calls.length
    for (const invalid of ['', '0']) {
      fireEvent.change(maxNudges, { target: { value: invalid } })
      fireEvent.blur(maxNudges)
      expect(maxNudges).toHaveValue(3)
    }
    expect(onUpdate).toHaveBeenCalledTimes(callsBeforeBlank)

    fireEvent.click(screen.getByRole('checkbox', { name: 'Send reminders' }))
    expect(onUpdate).toHaveBeenLastCalledWith(baseConfig)
  })

  it('defaults the reminder interval inside a short approval deadline', () => {
    vi.spyOn(Date, 'now').mockReturnValue(Date.parse('2026-07-14T12:00:00Z'))
    const onUpdate = vi.fn()
    const timeoutConfig = { decisionTimeoutMs: 300_000, onTimeout: 'fail' }
    const view = render(
      <QuickConfigEditor {...emptyWorkflowGraph} nodeId="approval-step" type="approval" config={timeoutConfig} tools={[]} onUpdate={onUpdate} />,
    )
    fireEvent.click(screen.getByRole('checkbox', { name: 'Send reminders' }))
    expect(onUpdate).toHaveBeenLastCalledWith({ ...timeoutConfig, nudgeEveryMs: 75_000, maxNudges: 3 })

    const untilConfig = { until: '2026-07-14T12:02:00Z', onTimeout: 'fail' }
    view.rerender(
      <QuickConfigEditor {...emptyWorkflowGraph} nodeId="approval-step" type="approval" config={untilConfig} tools={[]} onUpdate={onUpdate} />,
    )
    fireEvent.click(screen.getByRole('checkbox', { name: 'Send reminders' }))
    expect(onUpdate).toHaveBeenLastCalledWith({ ...untilConfig, nudgeEveryMs: 60_000, maxNudges: 3 })
  })

  it('localizes approval reminder controls in Spanish', () => {
    initI18n('es')
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="approval-step"
        type="approval"
        config={{ nudgeEveryMs: 600_000, maxNudges: 4 }}
        tools={[]}
        onUpdate={vi.fn()}
      />,
    )

    expect(screen.getByRole('checkbox', { name: 'Enviar recordatorios' })).toBeChecked()
    expect(screen.getByLabelText('Intervalo de recordatorio (segundos)')).toHaveValue(600)
    expect(screen.getByLabelText('Máximo de recordatorios')).toHaveValue(4)
  })

  it('switches wait_until between mutually exclusive duration and absolute modes', () => {
    vi.spyOn(Date, 'now').mockReturnValue(Date.parse('2026-07-14T12:00:00Z'))
    const onUpdate = vi.fn()
    const view = render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="wait-step"
        type="wait_until"
        config={{ duration: 'PT5M' }}
        tools={[]}
        workflowNodes={[]}
        workflowEdges={[]}
        onUpdate={onUpdate}
      />,
    )

    fireEvent.change(screen.getByLabelText('Wait mode'), { target: { value: 'until' } })
    expect(onUpdate).toHaveBeenLastCalledWith({ until: '2026-07-14T13:00:00.000Z' })

    view.rerender(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="wait-step"
        type="wait_until"
        config={{ until: '2026-07-14T13:00:00.000Z' }}
        tools={[]}
        workflowNodes={[]}
        workflowEdges={[]}
        onUpdate={onUpdate}
      />,
    )
    expect(screen.getByLabelText('Wait mode')).toHaveValue('until')
    expect(screen.getByLabelText('Resume at')).toHaveAttribute('type', 'datetime-local')
    expect(screen.getByLabelText('Resume at')).toHaveAttribute('step', '0.001')
    expect(screen.getByLabelText('Resume at')).toHaveAccessibleDescription(expect.stringContaining('timezone'))
  })

  it('rejects local wall times skipped by a daylight-saving transition', () => {
    const previousTimeZone = process.env.TZ
    process.env.TZ = 'America/New_York'
    const onUpdate = vi.fn()
    try {
      render(
        <QuickConfigEditor
        {...emptyWorkflowGraph}
          nodeId="wait-step"
          type="wait_until"
          config={{ until: '2026-03-08T06:30:00.000Z' }}
          tools={[]}
          workflowNodes={[]}
          workflowEdges={[]}
          onUpdate={onUpdate}
        />,
      )

      const input = screen.getByLabelText('Resume at')
      fireEvent.change(input, { target: { value: '2026-03-08T02:30:00.000' } })
      fireEvent.blur(input)
      expect(input).toHaveAttribute('aria-invalid', 'true')
      expect(screen.getByRole('alert')).toHaveTextContent('daylight-saving transition')
      expect(onUpdate).not.toHaveBeenCalled()
    } finally {
      if (previousTimeZone === undefined) delete process.env.TZ
      else process.env.TZ = previousTimeZone
    }
  })

  it('preserves an existing repeated wall time and rejects newly authored daylight-saving overlaps', () => {
    const previousTimeZone = process.env.TZ
    process.env.TZ = 'America/New_York'
    const onUpdate = vi.fn()
    try {
      const view = render(
        <QuickConfigEditor
        {...emptyWorkflowGraph}
          nodeId="wait-step"
          type="wait_until"
          config={{ until: '2026-11-01T06:30:00.000Z' }}
          tools={[]}
          workflowNodes={[]}
          workflowEdges={[]}
          onUpdate={onUpdate}
        />,
      )

      const input = screen.getByLabelText('Resume at')
      expect(input).toHaveValue('2026-11-01T01:30')
      fireEvent.blur(input)
      expect(onUpdate).not.toHaveBeenCalled()

      view.rerender(
        <QuickConfigEditor
        {...emptyWorkflowGraph}
          nodeId="wait-step"
          type="wait_until"
          config={{ until: '2026-11-01T04:30:00.000Z' }}
          tools={[]}
          workflowNodes={[]}
          workflowEdges={[]}
          onUpdate={onUpdate}
        />,
      )
      fireEvent.change(input, { target: { value: '2026-11-01T01:30:00.000' } })
      fireEvent.blur(input)
      expect(input).toHaveAttribute('aria-invalid', 'true')
      expect(screen.getByRole('alert')).toHaveTextContent('skipped or repeated')
      expect(onUpdate).not.toHaveBeenCalled()
    } finally {
      if (previousTimeZone === undefined) delete process.env.TZ
      else process.env.TZ = previousTimeZone
    }
  })
})

describe('<QuickConfigEditor /> schedule validation', () => {
  it('marks cron grammar failures invalid without treating transport errors as validation failures', async () => {
    vi.useFakeTimers()
    vi.mocked(api)
      .mockResolvedValueOnce({ valid: false, nextFires: [] })
      .mockRejectedValueOnce(new Error('offline'))
    const onUpdate = vi.fn()
    const view = render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="schedule-step"
        type="schedule"
        config={{ cronExpression: 'invalid', enabled: true }}
        tools={[]}
        onUpdate={onUpdate}
      />,
    )

    const input = screen.getByLabelText('Cron expression')
    await act(async () => { await vi.advanceTimersByTimeAsync(250) })
    expect(input).toHaveAttribute('aria-invalid', 'true')
    expect(input).toHaveAttribute('aria-errormessage', expect.stringContaining('-preview'))

    view.rerender(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="schedule-step"
        type="schedule"
        config={{ cronExpression: '0 9 * * *', enabled: true }}
        tools={[]}
        onUpdate={onUpdate}
      />,
    )
    expect(input).not.toHaveAttribute('aria-invalid')
    await act(async () => { await vi.advanceTimersByTimeAsync(250) })
    expect(screen.getByText("The next runs couldn't be calculated right now.")).toBeInTheDocument()
    expect(input).not.toHaveAttribute('aria-invalid')
  })
})

describe('<QuickConfigEditor /> inbound webhook trigger', () => {
  it('edits the endpoint selector used by the authenticated ingestion route', () => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="incoming"
        type="webhook_received"
        config={{ endpointKey: 'incident-triage' }}
        tools={[]}
        onUpdate={onUpdate}
      />,
    )

    const endpointKey = screen.getByLabelText('Endpoint key')
    expect(endpointKey).toHaveValue('incident-triage')
    expect(screen.getByText(/stable eventId/)).toBeInTheDocument()
    fireEvent.change(endpointKey, { target: { value: 'model-rollout' } })

    expect(onUpdate).toHaveBeenLastCalledWith({ endpointKey: 'model-rollout' })
  })

  it('configures signed inbound webhook providers with vault credential, allowed events, and callback URL', () => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="on_github"
        type="webhook_received"
        config={{ provider: 'github', webhookCredential: 'gh-secret', allowedEvents: ['pull_request.opened'] }}
        tools={[]}
        currentWorkflowId="wf-pr-triage"
        onUpdate={onUpdate}
      />,
    )

    expect(screen.getByLabelText('Source')).toHaveValue('github')
    expect(screen.getByLabelText('Webhook signing credential')).toHaveValue('gh-secret')
    expect(screen.getByLabelText('Allowed events (optional)')).toHaveValue('pull_request.opened')
    expect(screen.getByLabelText('Webhook URL')).toHaveValue(
      'http://localhost:7311/webhooks/inbound/github/wf-pr-triage/on_github',
    )

    fireEvent.change(screen.getByLabelText('Allowed events (optional)'), {
      target: { value: 'pull_request.opened, issues.opened' },
    })
    expect(onUpdate).toHaveBeenLastCalledWith({
      provider: 'github',
      webhookCredential: 'gh-secret',
      allowedEvents: ['pull_request.opened', 'issues.opened'],
    })
  })

  it('authors dedupeKeyExpr, bounds its window, and removes both keys when the key is cleared', () => {
    const onUpdate = vi.fn()
    const base = { provider: 'github', webhookCredential: 'gh-secret' }
    const key = '{{trigger.pullRequest.id}}'
    const renderWith = (config: Record<string, unknown>) => (
      <QuickConfigEditor {...emptyWorkflowGraph} nodeId="on_github" type="webhook_received" config={config} tools={[]} onUpdate={onUpdate} />
    )
    const view = render(renderWith(base))

    expect(screen.getByLabelText('Deduplication key')).toHaveAttribute('placeholder', key)
    expect(screen.queryByLabelText('Deduplication window (seconds)')).toBeNull()
    fireEvent.change(screen.getByLabelText('Deduplication key'), { target: { value: ` ${key}` } })
    expect(onUpdate).toHaveBeenLastCalledWith({ ...base, dedupeKeyExpr: key })

    view.rerender(renderWith({ ...base, dedupeKeyExpr: key }))
    const windowInput = screen.getByLabelText('Deduplication window (seconds)')
    expect(windowInput).toHaveValue(null)
    expect(windowInput).toHaveAttribute('placeholder', '3600')
    fireEvent.change(windowInput, { target: { value: '9999999' } })
    fireEvent.blur(windowInput)
    expect(onUpdate).toHaveBeenLastCalledWith({ ...base, dedupeKeyExpr: key, dedupeWindowSeconds: 2_592_000 })

    view.rerender(renderWith({ ...base, dedupeKeyExpr: key, dedupeWindowSeconds: 900 }))
    fireEvent.change(screen.getByLabelText('Deduplication key'), { target: { value: '' } })
    expect(onUpdate).toHaveBeenLastCalledWith(base)
  })
})

describe('<QuickConfigEditor /> trigger event replay panel', () => {
  it('remounts per webhook node so one node\'s replay state never shows on another', () => {
    replayPanelMounts.length = 0
    const props = { ...emptyWorkflowGraph, type: 'webhook_received', config: {}, tools: [], onUpdate: vi.fn(), currentWorkflowId: 'wf-pr-triage' }
    const view = render(<QuickConfigEditor {...props} nodeId="on_github" />)
    view.rerender(<QuickConfigEditor {...props} nodeId="on_stripe" />)
    expect(replayPanelMounts).toEqual(['on_github', 'on_stripe'])
  })
})

describe('<QuickConfigEditor /> PagerDuty workflow trigger', () => {
  it('uses the normal Inspector for the signing credential and derived callback', () => {
    const onUpdate = vi.fn()
    render(
      <QuickConfigEditor
        {...emptyWorkflowGraph}
        nodeId="on_pagerduty"
        type="pagerduty_incident"
        config={{ webhookCredential: 'pagerduty-webhook', rateLimitPerMin: 120 }}
        tools={[]}
        currentWorkflowId="pagerduty-off-hours"
        onUpdate={onUpdate}
      />,
    )

    expect(screen.getByLabelText('Webhook signing credential')).toHaveValue('pagerduty-webhook')
    expect(screen.getByLabelText('PagerDuty callback URL')).toHaveValue(
      'http://localhost:7311/webhooks/pagerduty/pagerduty-off-hours/on_pagerduty',
    )
    expect(screen.getByLabelText('Maximum events per minute')).toHaveValue(120)
    expect(screen.getByText(/Store the PagerDuty V3 secret/)).toBeVisible()

    fireEvent.change(screen.getByLabelText('Webhook signing credential'), {
      target: { value: 'pagerduty-signing-prod' },
    })
    expect(onUpdate).toHaveBeenLastCalledWith({
      webhookCredential: 'pagerduty-signing-prod',
      rateLimitPerMin: 120,
    })
  })
})
