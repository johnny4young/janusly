import { beforeEach } from 'vitest'
import { initI18n } from '../i18n'
import { bootstrapTestCatalogs } from './i18n-bootstrap'

await bootstrapTestCatalogs()

beforeEach(() => {
  initI18n('en')
})
