const formatters = new Map<string, Intl.NumberFormat>()

/** "1h", "~2 min": one cached `Intl.NumberFormat` per locale, unit and width. */
export function formatUnit(value: number, unit: 'second' | 'minute' | 'hour' | 'day', locale: string, unitDisplay: 'narrow' | 'short' = 'short'): string {
  const key = `${locale}|${unit}|${unitDisplay}`
  let formatter = formatters.get(key)
  if (!formatter) formatters.set(key, formatter = new Intl.NumberFormat(locale, { style: 'unit', unit, unitDisplay }))
  return formatter.format(value)
}
