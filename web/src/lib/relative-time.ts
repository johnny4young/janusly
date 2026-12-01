type Unit = 'second' | 'minute' | 'hour' | 'day'

/** The delta in the largest unit under the next one. */
function largestUnit(deltaSeconds: number): [number, Unit] {
  if (Math.abs(deltaSeconds) < 60) return [deltaSeconds, 'second']
  const minutes = Math.round(deltaSeconds / 60)
  if (Math.abs(minutes) < 60) return [minutes, 'minute']
  const hours = Math.round(minutes / 60)
  if (Math.abs(hours) < 24) return [hours, 'hour']
  return [Math.round(hours / 24), 'day']
}

/** "3 min ago" in the locale, in the largest unit under the next one. */
export function relativeTime(iso: string, locale: string, now = Date.now(), style: Intl.RelativeTimeFormatStyle = 'long'): string {
  const ts = new Date(iso).getTime()
  if (Number.isNaN(ts)) return iso
  return new Intl.RelativeTimeFormat(locale, { numeric: 'auto', style }).format(...largestUnit(Math.round((ts - now) / 1000)))
}

/** "3 min" / "2 h" without the "ago" words, for labels a narrow column must not cut; "now" under a minute. */
export function compactAgo(iso: string, locale: string, now = Date.now()): string {
  const ts = new Date(iso).getTime()
  if (Number.isNaN(ts)) return iso
  const [value, unit] = largestUnit(Math.round(Math.max(0, now - ts) / 1000))
  return unit === 'second'
    ? new Intl.RelativeTimeFormat(locale, { numeric: 'auto', style: 'narrow' }).format(0, 'second')
    : new Intl.NumberFormat(locale, { style: 'unit', unit, unitDisplay: 'short' }).format(value)
}
