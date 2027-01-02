import type { DspBand, EqBand, EqKind, FilterType } from './api'

/** What the graph needs to know about a band. */
export interface Band {
  enabled: boolean
  kind: EqKind
  freq: number
  gain_db: number
  q: number
  /** The same filter several times in a row, for steeper slopes. */
  sections?: number
  /** Shelves with a high Q overshoot. Those of the speaker processing never do. */
  resonant?: boolean
  dynamic?: DspBand['dynamic']
}

/** Frequency from 20 Hz to 20 kHz, on a logarithmic scale from 0 to 1. */
export const place = (hz: number) => Math.log(hz / 20) / Math.log(1000)

/** Other kinds cut or turn the phase, whatever their gain says. */
export const hasGain = (kind: EqKind) =>
  kind === 'bell' || kind === 'low_shelf' || kind === 'high_shelf'

/** Frequency response of one band in dB. The same formulas as in the client (RBJ cookbook). */
export function bandResponse(b: Band, rate = 48_000): (hz: number) => number {
  if (!b.enabled || b.kind === 'all_pass' || (hasGain(b.kind) && b.gain_db === 0)) return () => 0
  const w0 = 2 * Math.PI * Math.min(b.freq / rate, 0.49)
  const cos = Math.cos(w0)
  const shelf = b.kind === 'low_shelf' || b.kind === 'high_shelf'
  const alpha = Math.sin(w0) / (2 * (shelf && !b.resonant ? Math.min(b.q, Math.SQRT1_2) : b.q))
  const a = Math.pow(10, b.gain_db / 40)
  const pole: [number, number, number] = [1 + alpha, -2 * cos, 1 - alpha]
  let c: [number, number, number, number, number, number]
  switch (b.kind) {
    case 'bell':
      c = [1 + alpha * a, -2 * cos, 1 - alpha * a, 1 + alpha / a, -2 * cos, 1 - alpha / a]
      break
    case 'notch':
      c = [1, -2 * cos, 1, ...pole]
      break
    case 'low_pass':
      c = [(1 - cos) / 2, 1 - cos, (1 - cos) / 2, ...pole]
      break
    case 'high_pass':
      c = [(1 + cos) / 2, -1 - cos, (1 + cos) / 2, ...pole]
      break
    default: {
      const s = b.kind === 'low_shelf' ? 1 : -1
      const r = 2 * Math.sqrt(a) * alpha
      c = [
        a * (a + 1 - s * (a - 1) * cos + r),
        s * 2 * a * (a - 1 - s * (a + 1) * cos),
        a * (a + 1 - s * (a - 1) * cos - r),
        a + 1 + s * (a - 1) * cos + r,
        s * -2 * (a - 1 + s * (a + 1) * cos),
        a + 1 + s * (a - 1) * cos - r,
      ]
    }
  }
  const scale = 10 * (b.sections ?? 1)
  return (hz: number) => {
    const w = 2 * Math.PI * Math.min(hz / rate, 0.5)
    const power = (x: number, y: number, z: number) => {
      const re = x + y * Math.cos(w) + z * Math.cos(2 * w)
      const im = y * Math.sin(w) + z * Math.sin(2 * w)
      return re * re + im * im
    }
    return scale * Math.log10(power(c[0], c[1], c[2]) / power(c[3], c[4], c[5]) + 1e-12)
  }
}

export function bandDb(b: Band, hz: number, rate?: number): number {
  return bandResponse(b, rate)(hz)
}

/** The equalizer of a source is older and has names of its own. */
export function fromSource(b: Readonly<EqBand>): Band {
  const kind = b.filter_type === 'peaking' ? 'bell' : b.filter_type
  const pass = kind === 'low_pass' || kind === 'high_pass'
  return {
    enabled: b.enabled,
    kind,
    freq: b.freq_hz,
    gain_db: b.gain_db,
    q: b.q,
    resonant: true,
    sections: pass ? Math.round((b.slope_db_per_oct ?? 12) / 12) : 1,
  }
}

export function toSource(b: Band): EqBand {
  return {
    filter_type: (b.kind === 'bell' ? 'peaking' : b.kind) as FilterType,
    freq_hz: Math.round(b.freq),
    gain_db: b.gain_db,
    q: b.q,
    slope_db_per_oct: 12 * (b.sections ?? 1),
    enabled: b.enabled,
  }
}
