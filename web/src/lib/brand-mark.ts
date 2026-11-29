/** Mark geometry on a 64-unit tile; a test keeps the files in `public/` drawing the same shapes. */
export const BRAND_MARK = {
  tileRadius: 15,
  flow: 'M19 29C19 40 32 34 32 46M45 29C45 40 32 34 32 46',
  flowWidth: 4.6,
  step: { x: 24.6, y: 42, size: 14.8, radius: 4 },
  head: { cx: 19, cy: 12.5, r: 5.6 },
  shoulders: 'M8.5 29.5c0-6.2 4.7-9.5 10.5-9.5s10.5 3.3 10.5 9.5z',
  spark: 'M45 6.5c.9 6.7 4.3 10.1 11 11-6.7.9-10.1 4.3-11 11-.9-6.7-4.3-10.1-11-11 6.7-.9 10.1-4.3 11-11z',
} as const

/** Crops of the tile that frame the spark and the person alone, for the actor glyphs. */
export const SPARK_VIEWBOX = '34 6.5 22 22'
export const PERSON_VIEWBOX = '7.7 6.9 22.6 22.6'
