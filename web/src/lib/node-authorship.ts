import type { WorkflowDefinition } from '../types'

type StepShape = { type: string; label?: string; config?: unknown }

/** Who last changed a step: the saved version, or the unsaved draft on the canvas. */
export type StepAuthorship<Row> = { row: Row } | 'draft'

function stable(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(stable)
  if (value && typeof value === 'object') {
    return Object.fromEntries(Object.keys(value).sort().map(key => [key, stable((value as Record<string, unknown>)[key])]))
  }
  return value
}

/** A step's content; moving it on the canvas is not a change. */
export function stepFingerprint(step: StepShape): string {
  return JSON.stringify([step.type, step.label?.trim() ?? '', stable(step.config ?? {})])
}

const byDocument = new WeakMap<WorkflowDefinition, Map<string, string>>()
function fingerprints(workflow: WorkflowDefinition): Map<string, string> {
  let known = byDocument.get(workflow)
  if (!known) byDocument.set(workflow, known = new Map(workflow.nodes.map(node => [node.id, stepFingerprint(node)])))
  return known
}

/**
 * Attributes each canvas step to the oldest version of the unbroken run, ending
 * at the canvas version, in which it has its current content. `history` holds
 * the canvas version and older ones, newest first; `complete` says it reaches
 * the first version. A step still unchanged at the end of an incomplete history
 * stays unattributed rather than credited to the oldest version read.
 */
export function attributeSteps<Row extends { version: number; dagJson: WorkflowDefinition }>(
  canvas: ReadonlyMap<string, string>,
  history: readonly Row[],
  complete: boolean,
): Map<string, StepAuthorship<Row>> {
  const out = new Map<string, StepAuthorship<Row>>()
  const saved = history[0] ? fingerprints(history[0].dagJson) : new Map<string, string>()
  const open = new Map<string, Row>()
  for (const [id, fingerprint] of canvas) {
    if (saved.get(id) !== fingerprint) out.set(id, 'draft')
    else open.set(id, history[0])
  }
  for (const row of history.slice(1)) {
    if (open.size === 0) break
    const older = fingerprints(row.dagJson)
    for (const [id, newer] of open) {
      if (older.get(id) === canvas.get(id)) open.set(id, row)
      else {
        out.set(id, { row: newer })
        open.delete(id)
      }
    }
  }
  if (complete) for (const [id, row] of open) out.set(id, { row })
  return out
}
