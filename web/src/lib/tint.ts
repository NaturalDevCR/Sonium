/** A color for something without artwork, always the same for the same name. */
export function hue(seed: string): number {
  let h = 2166136261
  for (const c of seed) h = Math.imul(h ^ c.codePointAt(0)!, 16777619)
  return (h >>> 0) % 360
}
