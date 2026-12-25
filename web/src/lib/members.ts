import { isRecord } from './guards'

export type Member = { userId: string; email?: string | null; role?: string | null }

/** The people of `GET /members` a form can offer; malformed rows are dropped. */
export function parseMembers(value: unknown): Member[] {
  if (!Array.isArray(value)) return []
  return value.filter((member): member is Member => isRecord(member)
    && typeof member.userId === 'string'
    && (member.email === undefined || member.email === null || typeof member.email === 'string')
    && (member.role === undefined || member.role === null || typeof member.role === 'string'))
}
