/** The words of a name, or of an email's local part, that start with a letter. */
export function nameWords(source: string): string[] {
  const local = source.includes('@') ? source.slice(0, source.indexOf('@')) : source
  return local.split(/[\s._-]+/).filter(word => /^\p{L}/u.test(word))
}

/** Two-letter initials from a name or an email's local part. */
export function monogramOf(source: string): string | null {
  const words = nameWords(source)
  if (words.length === 0) return null
  const letters = words.length === 1 ? words[0].slice(0, 2) : words[0][0] + words[words.length - 1][0]
  return letters.toLocaleUpperCase()
}
