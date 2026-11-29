import { readdirSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import { contrastRatio as contrast } from '../test/contrast'

const css = readFileSync(resolve(process.cwd(), 'src/styles/foundations.css'), 'utf8')

function block(selector: string): string {
  const start = css.indexOf(`${selector} {`)
  if (start < 0) throw new Error(`missing ${selector}`)
  return css.slice(start, css.indexOf('\n}', start))
}

function hexTokens(source: string): Map<string, string> {
  return new Map([...source.matchAll(/(--[a-z0-9-]+):\s*(#[0-9a-f]{6});/gi)].map((m) => [m[1]!, m[2]!.toLowerCase()]))
}

const rootAliases = block(':root,\n[data-surface="page"]')
const light = new Map([...hexTokens(block('@theme')), ...hexTokens(rootAliases)])
const dark = new Map([...light, ...hexTokens(block('[data-theme="dark"],\n[data-theme="dark"] [data-surface="page"]'))])

function value(tokens: Map<string, string>, name: string): string {
  const hex = tokens.get(name)
  if (!hex) throw new Error(`missing ${name}`)
  return hex
}

const inks = ['primary-text', 'accent-text', 'success-text', 'warning-text', 'danger-text', 'info-text', 'muted', 'ink']
const grounds = ['surface', 'bg', 'surface-muted']

describe('palette contrast', () => {
  for (const [theme, tokens] of [['light', light], ['dark', dark]] as const) {
    it(`keeps every text ink at AA on the ${theme} grounds`, () => {
      for (const ink of inks) {
        for (const ground of grounds) {
          const ratio = contrast(value(tokens, `--color-we-${ink}`), value(tokens, `--color-we-${ground}`))
          expect(ratio, `${theme} ${ink} on ${ground}`).toBeGreaterThanOrEqual(4.5)
        }
      }
    })

    it(`keeps each status ink at AA on its own soft ground in ${theme}`, () => {
      for (const role of ['primary', 'accent', 'success', 'warning', 'danger', 'info']) {
        const ratio = contrast(value(tokens, `--color-we-${role}-text`), value(tokens, `--color-we-${role}-soft`))
        expect(ratio, `${theme} ${role}`).toBeGreaterThanOrEqual(4.5)
      }
    })

    it(`keeps white glyphs at AA on the solid fills in ${theme}`, () => {
      for (const fill of ['primary', 'primary-strong', 'agent', 'danger-solid']) {
        const ratio = contrast(value(tokens, '--color-we-brand-glyph'), value(tokens, `--color-we-${fill}`))
        expect(ratio, `${theme} ${fill}`).toBeGreaterThanOrEqual(4.5)
      }
    })
  }

  it('keeps the navy bar text and machine voice at AA', () => {
    const navy = value(light, '--color-we-navy')
    for (const ground of [navy, value(light, '--we-navy-raised'), value(light, '--we-navy-raised-2')]) {
      for (const ink of ['--we-on-navy', '--we-on-navy-soft', '--we-on-navy-muted', '--we-on-navy-link', '--we-on-navy-success']) {
        expect(contrast(value(light, ink), ground), `${ink} on ${ground}`).toBeGreaterThanOrEqual(4.5)
      }
    }
    expect(contrast(value(light, '--color-we-ink-machine'), navy)).toBeGreaterThanOrEqual(4.5)
    expect(contrast(value(light, '--we-on-warning'), value(light, '--color-we-warning'))).toBeGreaterThanOrEqual(4.5)
  })
})

describe('palette roles', () => {
  it('exposes the role and numeral tokens', () => {
    for (const alias of ['--we-people', '--we-people-text', '--we-people-soft', '--we-agent', '--we-agent-text', '--we-agent-soft', '--we-navy', '--we-ink-machine']) {
      expect(rootAliases, alias).toContain(`${alias}:`)
    }
    expect(css).toMatch(/--font-numeral: "Fraunces Numerals"/)
  })

  it('never paints text with a status or brand fill', () => {
    const fillAsText = /(?:^|[;{\s])color:\s*var\(--we-(?:success|warning|danger|info|accent|primary|agent|people)(?:,[^)]*)?\)/
    const offenders = readdirSync(resolve(process.cwd(), 'src'), { recursive: true, encoding: 'utf8' })
      .filter((file) => file.endsWith('.css'))
      .filter((file) => fillAsText.test(readFileSync(resolve(process.cwd(), 'src', file), 'utf8')))
    expect(offenders).toEqual([])
  })
})
