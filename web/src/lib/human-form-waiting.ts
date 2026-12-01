import type { RunNode, WorkflowInputSchemaShape } from '../types'
import { asRecord } from './guards'

export type HumanFormWaiting = {
  title?: string
  description?: string
  schema: WorkflowInputSchemaShape
  initialValues?: unknown
  resumeToken: string
}

/** A waiting human form with everything the resume route needs, or null. */
export function readHumanFormWaiting(node: RunNode): HumanFormWaiting | null {
  const data = asRecord(asRecord(node.stateJson)?.waiting)
  if (data?.kind !== 'human_form') return null
  if (typeof data.resumeToken !== 'string' || !data.resumeToken) return null
  if (!isWorkflowInputSchemaShape(data.schema)) return null
  return {
    title: typeof data.title === 'string' ? data.title : undefined,
    description: typeof data.description === 'string' ? data.description : undefined,
    schema: data.schema,
    initialValues: data.initialValues,
    resumeToken: data.resumeToken,
  }
}

function isWorkflowInputSchemaShape(value: unknown): value is WorkflowInputSchemaShape {
  const schema = asRecord(value)
  if (!schema || !['string', 'number', 'boolean', 'object', 'array'].includes(String(schema.type))) return false
  if (schema.properties !== undefined) {
    const properties = asRecord(schema.properties)
    if (!properties) return false
    for (const child of Object.values(properties)) {
      if (!isWorkflowInputSchemaShape(child)) return false
    }
  }
  if (schema.items !== undefined && !isWorkflowInputSchemaShape(schema.items)) return false
  if (schema.required !== undefined && (!Array.isArray(schema.required) || !schema.required.every(item => typeof item === 'string'))) return false
  if (schema.enum !== undefined && !Array.isArray(schema.enum)) return false
  return true
}
