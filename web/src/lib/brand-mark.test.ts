import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'

import { BRAND_MARK } from './brand-mark'

const MARK_FILES = ['logomark.svg', 'logomark-navy.svg', 'logomark-mono.svg', 'logo.svg', 'logo-navy.svg']

describe('brand mark files', () => {
  it.each(MARK_FILES)('%s draws the same person, spark and step as the in-app mark', (file) => {
    const svg = readFileSync(resolve(__dirname, '../../public', file), 'utf8')
    const { step, head } = BRAND_MARK
    expect(svg).toContain(`d="${BRAND_MARK.flow}"`)
    expect(svg).toContain(`stroke-width="${BRAND_MARK.flowWidth}"`)
    expect(svg).toContain(`d="${BRAND_MARK.shoulders}"`)
    expect(svg).toContain(`d="${BRAND_MARK.spark}"`)
    expect(svg).toContain(`<circle cx="${head.cx}" cy="${head.cy}" r="${head.r}"`)
    expect(svg).toContain(`<rect x="${step.x}" y="${step.y}" width="${step.size}" height="${step.size}" rx="${step.radius}"`)
  })

  it('links the SVG, PNG and touch icons from the page shell', () => {
    const html = readFileSync(resolve(__dirname, '../../index.html'), 'utf8')
    for (const href of ['/logomark.svg', '/favicon-32.png', '/favicon-16.png', '/apple-touch-icon.png']) {
      expect(html).toContain(`href="${href}"`)
    }
  })
})
