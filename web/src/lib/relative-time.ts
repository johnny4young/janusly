/** "3 min ago" in the locale, in the largest unit under the next one. */
export function relativeTime(iso: string, locale: string, now = Date.now(), style: Intl.RelativeTimeFormatStyle = 'long'): string {
  const ts = new Date(iso).getTime()
  if (Number.isNaN(ts)) return iso
  const deltaSeconds = Math.round((ts - now) / 1000)
  const fmt = new Intl.RelativeTimeFormat(locale, { numeric: 'auto', style })
  if (Math.abs(deltaSeconds) < 60) return fmt.format(deltaSeconds, 'second')
  const minutes = Math.round(deltaSeconds / 60)
  if (Math.abs(minutes) < 60) return fmt.format(minutes, 'minute')
  const hours = Math.round(minutes / 60)
  if (Math.abs(hours) < 24) return fmt.format(hours, 'hour')
  return fmt.format(Math.round(hours / 24), 'day')
}
