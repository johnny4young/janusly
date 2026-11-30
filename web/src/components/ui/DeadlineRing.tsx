import { useNow } from '../../hooks/useNow'
import { useT } from '../../i18n'
import type { Translate } from '../../i18n/resources'
import './DeadlineRing.css'

const MINUTE_MS = 60_000
const HOUR_MS = 60 * MINUTE_MS
/** The approval window the ring assumes when the request's start is unknown. */
const DEFAULT_WINDOW_MS = 30 * MINUTE_MS
const LAST_MINUTES_MS = 5 * MINUTE_MS
const RADIUS = 29

export type DeadlineTone = 'fresh' | 'waiting' | 'closing' | 'expired'

export type DeadlineState = { tone: DeadlineTone; value: number; unit: 'min' | 'h'; fraction: number }

/** Green for the first sixth of the window, red for the last five minutes (or last sixth of a shorter one). */
export function deadlineState(deadlineMs: number, nowMs: number, windowMs = DEFAULT_WINDOW_MS): DeadlineState {
  const remaining = Math.max(0, deadlineMs - nowMs)
  const fraction = Math.min(1, remaining / windowMs)
  const tone: DeadlineTone = remaining === 0 ? 'expired'
    : remaining <= Math.min(LAST_MINUTES_MS, windowMs / 6) ? 'closing'
      : fraction > 5 / 6 ? 'fresh'
        : 'waiting'
  // Whole hours are floored so the face never promises more time than is left.
  if (remaining >= HOUR_MS) return { tone, value: Math.floor(remaining / HOUR_MS), unit: 'h', fraction }
  return { tone, value: Math.ceil(remaining / MINUTE_MS), unit: 'min', fraction }
}

function leftLabel(state: DeadlineState, t: Translate): string {
  return t(state.unit === 'h' ? 'deadline.hoursLeft' : 'deadline.minutesLeft', { count: state.value })
}

/** The ring's state for a request, emptying over its own window (or the default one without a start). */
export function requestDeadlineState(deadlineAt: string, startedAt: string | null | undefined, now: number): DeadlineState | null {
  const deadlineMs = Date.parse(deadlineAt)
  if (!Number.isFinite(deadlineMs)) return null
  const startMs = startedAt ? Date.parse(startedAt) : Number.NaN
  return deadlineState(deadlineMs, now, startMs < deadlineMs ? deadlineMs - startMs : DEFAULT_WINDOW_MS)
}

/** The time left as the ring reads it ("18 minutes left"); null without a deadline or once it passed. */
export function deadlineLeftLabel(deadlineAt: string | null | undefined, nowMs: number, t: Translate): string | null {
  const deadlineMs = deadlineAt ? Date.parse(deadlineAt) : Number.NaN
  if (!Number.isFinite(deadlineMs)) return null
  const state = deadlineState(deadlineMs, nowMs)
  return state.tone === 'expired' ? null : leftLabel(state, t)
}

type DeadlineRingProps = {
  deadlineAt: string
  /** When the request was made; the ring empties over that window. */
  startedAt?: string | null
  /** Caller's clock; the ring follows the shared clock when omitted. */
  now?: number
  size?: number
  /** Visible text once the deadline passes, e.g. what expiry means for this request. */
  expiredLabel?: string
  testId?: string
}

/** A ring that empties as a decision deadline approaches, with the time left in the middle. */
export function DeadlineRing({ deadlineAt, startedAt, now, size = 44, expiredLabel, testId }: DeadlineRingProps) {
  const { t } = useT()
  const sharedNow = useNow(now === undefined)
  const state = requestDeadlineState(deadlineAt, startedAt, now ?? sharedNow)
  if (!state) return null
  const expired = state.tone === 'expired'
  const label = expired
    ? expiredLabel ?? t('deadline.expired')
    : leftLabel(state, t)
  return (
    <span className="ui-deadline" data-tone={state.tone} data-testid={testId}>
      <span className="ui-deadline__ring" role="img" aria-label={label} style={{ width: size, height: size }}>
        <svg viewBox="0 0 64 64" aria-hidden="true">
          <circle className="ui-deadline__track" cx="32" cy="32" r={RADIUS} />
          <circle
            className="ui-deadline__arc"
            cx="32"
            cy="32"
            r={RADIUS}
            pathLength={100}
            strokeDasharray={`${Math.round(state.fraction * 100)} 100`}
            transform="rotate(-90 32 32)"
          />
        </svg>
        <span className="ui-deadline__value we-numeral" style={{ fontSize: Math.round(size * 0.375) }} aria-hidden="true">
          {state.value}
          {state.unit === 'h' && <small>h</small>}
        </span>
      </span>
      {expired && <span className="ui-deadline__caption" aria-hidden="true">{label}</span>}
    </span>
  )
}
