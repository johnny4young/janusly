import { useState } from 'react'

import { useT } from '../i18n'
import { Button } from './ui/Button'

/** Pages in the run's earlier events; Timeline and Steps both need them. */
export function LoadOlderEvents({ onLoad }: { onLoad: () => void | Promise<void> }) {
  const { t } = useT()
  const [loading, setLoading] = useState(false)
  return (
    <Button
      size="sm"
      disabled={loading}
      data-testid="run-steps-load-older"
      onClick={async () => {
        setLoading(true)
        try {
          await onLoad()
        } finally {
          setLoading(false)
        }
      }}
    >
      {t(loading ? 'common.loading' : 'rightPanel.reasoning.loadOlder')}
    </Button>
  )
}
