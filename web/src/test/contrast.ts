/** WCAG 2 contrast ratio between two colours given as `#rrggbb` or `rgb()`/`rgba()` strings. */
export function contrastRatio(foreground: string, background: string): number {
  const [lighter, darker] = [luminance(foreground), luminance(background)].sort((a, b) => b - a)
  return (lighter! + 0.05) / (darker! + 0.05)
}

function channels(color: string): number[] {
  const hex = /^#([0-9a-f]{6})$/i.exec(color)?.[1]
  const values = hex
    ? [0, 2, 4].map((i) => parseInt(hex.slice(i, i + 2), 16))
    : color.match(/\d+(?:\.\d+)?/g)?.slice(0, 3).map(Number)
  if (!values || values.length !== 3) throw new Error(`Expected a hex or RGB color, received ${color}`)
  return values
}

function luminance(color: string): number {
  const [red, green, blue] = channels(color).map((channel) => {
    const normalized = channel / 255
    return normalized <= 0.04045 ? normalized / 12.92 : ((normalized + 0.055) / 1.055) ** 2.4
  })
  return (0.2126 * red!) + (0.7152 * green!) + (0.0722 * blue!)
}
