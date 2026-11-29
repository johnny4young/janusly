/** The Janusly mark; the gradient id is per instance so several marks can share a page. */
import { useId } from 'react'
import { useT } from '../i18n'
import { BRAND_MARK as M } from '../lib/brand-mark'

type BrandMarkProps = {
  size?: number
  withWordmark?: boolean
  className?: string
}

export function BrandMark({ size = 32, withWordmark = false, className }: BrandMarkProps) {
  const { t } = useT()
  const gradId = useId().replace(/[:]/g, '')
  const wordmarkSize = Math.round(size * 0.78)
  const glyph = 'var(--we-brand-glyph)'
  return (
    <span className={className ? `brand-mark-lockup ${className}` : 'brand-mark-lockup'}>
      <svg
        width={size}
        height={size}
        viewBox="0 0 64 64"
        role={withWordmark ? undefined : 'img'}
        aria-label={withWordmark ? undefined : t('app.brand')}
        aria-hidden={withWordmark ? 'true' : undefined}
        className="brand-mark-svg"
        data-testid="brand-mark"
      >
        <defs>
          <linearGradient id={`brand-${gradId}`} x1="0" x2="1" y1="0" y2="1">
            <stop offset="0" stopColor="var(--we-primary)" />
            <stop offset="1" stopColor="var(--we-accent)" />
          </linearGradient>
        </defs>
        <rect width="64" height="64" rx={M.tileRadius} fill={`url(#brand-${gradId})`} />
        <path d={M.flow} stroke={glyph} strokeWidth={M.flowWidth} strokeLinecap="round" fill="none" />
        <rect x={M.step.x} y={M.step.y} width={M.step.size} height={M.step.size} rx={M.step.radius} fill={glyph} />
        <circle cx={M.head.cx} cy={M.head.cy} r={M.head.r} fill={glyph} />
        <path d={M.shoulders} fill={glyph} />
        <path d={M.spark} fill={glyph} />
      </svg>
      {withWordmark && (
        <span className="brand-mark-word" style={{ fontSize: wordmarkSize * 0.42 }}>
          {t('app.brand')}
        </span>
      )}
    </span>
  )
}
