import { getResolvedLocale } from '../i18n'

/** Joins items the way the active locale writes a list ("a, b and c"; "a, b" for `unit`). */
export function formatList(items: readonly string[], type: Intl.ListFormatType = 'conjunction'): string {
  return new Intl.ListFormat(getResolvedLocale(), { type }).format(items)
}
