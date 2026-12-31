import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { FormField, TextInput } from './Form'

describe('<FormField /> in Chromium', () => {
  it('flows a hint with inline markup as prose', () => {
    render(
      <FormField label="Cron" hint={<>Five fields: <code>0 9 * * *</code> daily.</>}>
        {(controlProps) => <TextInput {...controlProps} />}
      </FormField>,
    )
    // A flex parent would turn each run of text and code into its own column.
    expect(getComputedStyle(screen.getByText('0 9 * * *')).display).toBe('inline')
  })
})
