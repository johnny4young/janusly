import { describe, expect, it } from 'vitest'
import { attributeSteps, stepFingerprint } from './node-authorship'
import type { WorkflowDefinition } from '../types'

const step = (id: string, config: Record<string, unknown> = {}, label?: string) => ({ id, type: 'tool', config, ...(label ? { label } : {}) })
const version = (n: number, nodes: WorkflowDefinition['nodes']) => ({ version: n, dagJson: { nodes, edges: [] } as WorkflowDefinition })
const canvasOf = (nodes: WorkflowDefinition['nodes']) => new Map(nodes.map(node => [node.id, stepFingerprint(node)]))

describe('attributeSteps', () => {
  const v1 = version(1, [step('a'), step('b', { tool: 'x' })])
  const v2 = version(2, [step('a'), step('b', { tool: 'y' })])
  const v3 = version(3, [step('a'), step('b', { tool: 'y' }), step('c')])

  it('credits each step to the oldest version of its current content', () => {
    const out = attributeSteps(canvasOf(v3.dagJson.nodes), [v3, v2, v1], true)
    expect(Object.fromEntries([...out].map(([id, value]) => [id, value === 'draft' ? value : value.row.version]))).toEqual({ a: 1, b: 2, c: 3 })
  })

  it('marks steps edited on the canvas as draft and ignores key order and position', () => {
    const canvas = canvasOf([{ id: 'a', type: 'tool', config: {} }, step('b', { tool: 'z' })])
    const out = attributeSteps(canvas, [v2, v1], true)
    expect(out.get('a')).toEqual({ row: v1 })
    expect(out.get('b')).toBe('draft')
    expect(stepFingerprint({ type: 't', config: { x: 1, y: 2 } })).toBe(stepFingerprint({ type: 't', config: { y: 2, x: 1 } }))
  })

  it('leaves a step unattributed when the history read stops before its first version', () => {
    const out = attributeSteps(canvasOf(v3.dagJson.nodes), [v3, v2], false)
    expect(out.has('a')).toBe(false)
    expect(out.has('b')).toBe(false)
    expect(out.get('c')).toEqual({ row: v3 })
  })

  it('treats a relabel as a change', () => {
    const relabelled = version(4, [step('a', {}, 'Renamed'), step('b', { tool: 'y' }), step('c')])
    const out = attributeSteps(canvasOf(relabelled.dagJson.nodes), [relabelled, v3, v2, v1], true)
    expect(out.get('a')).toEqual({ row: relabelled })
  })
})
