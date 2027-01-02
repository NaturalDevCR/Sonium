import type { DspBand, DspPreset, DspSettings, EqKind } from './api'

/** The limits of the server. */
export const MAX_BANDS = 20
export const MAX_Q = 30

export function newBand(kind: EqKind = 'bell', freq = 1000, gain_db = 0, q = 1): DspBand {
  const dynamic = {
    enabled: false,
    range_db: -6,
    threshold_db: -30,
    attack_ms: 10,
    release_ms: 150,
  }
  return { enabled: true, kind, freq, gain_db, q, dynamic }
}

/** Another sound for the same speaker: what belongs to the loudspeaker stays. */
export function withSound(mine: DspSettings, sound: DspSettings): DspSettings {
  return { ...structuredClone(sound), speaker: mine.speaker, bypass: mine.bypass }
}

const sorted = (_: string, value: unknown) =>
  value && typeof value === 'object' && !Array.isArray(value)
    ? Object.fromEntries(Object.entries(value).sort(([a], [b]) => (a < b ? -1 : 1)))
    : value

export const sameSettings = (a: unknown, b: unknown) =>
  JSON.stringify(a, sorted) === JSON.stringify(b, sorted)

export function matching(presets: DspPreset[], mine: DspSettings): DspPreset | undefined {
  return presets.find((p) => sameSettings(withSound(mine, p.settings), mine))
}
