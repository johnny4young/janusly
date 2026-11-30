import { t as runtimeT } from '../i18n/runtime'

const UPPERCASE_WORD = /^(ai|api|csv|https?|id|ip|json|llm|mcp|pdf|sql|uri|url|usd|uuid)$/

/** An identifier's words, lower-cased except acronyms: `fetchApiKey` is fetch API key. */
export function identifierWords(key: string): string[] {
  return key
    .replace(/([A-Z]+)([A-Z][a-z])/g, '$1 $2')
    .replace(/([a-z0-9])([A-Z])/g, '$1 $2')
    .replace(/[_-]+/g, ' ')
    .trim()
    .split(/\s+/)
    .filter(Boolean)
    .map((word) => {
      const lower = word.toLowerCase()
      return UPPERCASE_WORD.test(lower) ? lower.toUpperCase() : lower
    })
}

function capitalize(word: string): string {
  return `${word.slice(0, 1).toUpperCase()}${word.slice(1)}`
}

/** Convert a durable input key into a readable form label without changing it. */
export function inputDisplayLabel(path: string): string {
  const key = path.split('.').at(-1)?.trim() ?? ''
  if (!key) return runtimeT('runInput.fallbackLabel')
  return identifierWords(key).map(capitalize).join(' ')
}

/** An identifier as a sentence: `get_charge` is Get charge; nothing readable keeps it as is. */
export function identifierSentence(key: string): string {
  const words = identifierWords(key)
  return words.length > 0 ? capitalize(words.join(' ')) : key
}
