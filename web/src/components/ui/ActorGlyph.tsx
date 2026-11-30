import { useT } from '../../i18n'
import { actorName, shortActorName, type Actor } from '../../lib/actors'
import { BRAND_MARK, PERSON_VIEWBOX, SPARK_VIEWBOX } from '../../lib/brand-mark'
import './ActorGlyph.css'

type ActorGlyphProps = {
  actor: Actor
  size?: 'sm' | 'md' | 'lg' | 'xl'
  /** Show the name beside the glyph; agents' names render in mono. */
  withName?: boolean
  /** Show a person's short name ("Ana R."); the full name stays in the tooltip and for screen readers. */
  short?: boolean
  testId?: string
}

const SYSTEM_MONOGRAM = 'SY'

/** Person = ink circle, agent = spark on cyan, Janusly AI = spark on the brand gradient, system = slate square. */
export function ActorGlyph({ actor, size = 'md', withName = false, short = false, testId }: ActorGlyphProps) {
  const { t } = useT()
  const name = actorName(actor, t)
  const label = actor.kind === 'agent' && actor.name ? t('actor.agentNamed', { name: actor.name }) : name
  const a11y = withName
    ? { 'aria-hidden': true }
    : { role: 'img', 'aria-label': label, title: label, 'data-testid': testId }
  const glyph = (
    <span className="ui-actor-glyph" data-kind={actor.kind} data-size={size} {...a11y}>
      <GlyphFace actor={actor} />
    </span>
  )
  if (!withName) return glyph
  const shown = short ? shortActorName(actor, t) : name
  return (
    <span className="ui-actor" data-testid={testId}>
      {glyph}
      <span className="ui-actor__name" data-kind={actor.kind} title={shown !== name ? name : undefined} aria-hidden={label !== shown || undefined}>{shown}</span>
      {label !== shown && <span className="we-sr-only">{label}</span>}
    </span>
  )
}

function GlyphFace({ actor }: { actor: Actor }) {
  if (actor.kind === 'agent' || actor.kind === 'ai') {
    return <svg viewBox={SPARK_VIEWBOX} aria-hidden="true"><path d={BRAND_MARK.spark} /></svg>
  }
  if (actor.kind === 'system') return actor.monogram ?? SYSTEM_MONOGRAM
  if (actor.monogram) return actor.monogram
  return (
    <svg viewBox={PERSON_VIEWBOX} aria-hidden="true" data-face="bust">
      <circle cx={BRAND_MARK.head.cx} cy={BRAND_MARK.head.cy} r={BRAND_MARK.head.r} />
      <path d={BRAND_MARK.shoulders} />
    </svg>
  )
}
