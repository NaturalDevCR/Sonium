/**
 * Reads the filters that REW and Equalizer APO write, for example:
 *
 *     Preamp: -6.5 dB
 *     Filter  1: ON  PK       Fc   63.0 Hz  Gain  -5.0 dB  Q  4.00
 */

import type { DspBand, EqKind } from './api'
import { hasGain } from './eq'
import { MAX_BANDS, MAX_Q, newBand } from './sound'

const KINDS: Record<string, EqKind> = {
  PK: 'bell',
  PEQ: 'bell',
  LS: 'low_shelf',
  LSC: 'low_shelf',
  HS: 'high_shelf',
  HSC: 'high_shelf',
  LP: 'low_pass',
  LPQ: 'low_pass',
  HP: 'high_pass',
  HPQ: 'high_pass',
  NO: 'notch',
  AP: 'all_pass',
}
/** For filters that come without a Q. The others need one. */
const USUAL_Q: Partial<Record<EqKind, number>> = {
  low_shelf: Math.SQRT1_2,
  high_shelf: Math.SQRT1_2,
  low_pass: Math.SQRT1_2,
  high_pass: Math.SQRT1_2,
  notch: 30,
}

export interface Problem {
  /** What it is about: a line, or how many filters did not fit. */
  line: string
  why: 'channel' | 'type' | 'incomplete' | 'limited' | 'many'
}

const NUMBER = '(-?\\d+(?:[.,]\\d+)?)'
const find = (line: string, pattern: string) => {
  const match = new RegExp(pattern.replace('#', NUMBER), 'i').exec(line)
  return match ? { value: Number(match[1]!.replace(',', '.')), unit: match[2] } : undefined
}
const clamp = (v: number, min: number, max: number) => Math.min(max, Math.max(min, v))
const round = (v: number, digits: number) => Number(v.toFixed(digits))

export function parseFilters(text: string) {
  const bands: DspBand[] = []
  const problems: Problem[] = []
  let preamp: number | undefined
  let left = 0

  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim()
    if (/^Channel\s*:/i.test(line) && !/:\s*all$/i.test(line)) {
      problems.push({ line, why: 'channel' })
      continue
    }
    preamp = find(line, '^Preamp\\s*:\\s*#\\s*dB')?.value ?? preamp
    // The title "Filter Settings file" has no colon.
    const head = /^(Filter\s*\d*)\s*:\s*(ON|OFF)\s+(\S+)/i.exec(line)
    if (!head) continue
    const name = head[1]!.replace(/\s+/g, ' ')
    const code = head[3]!.toUpperCase()
    if (code === 'NONE') continue
    const kind = KINDS[code]
    if (!kind) {
      problems.push({ line: name, why: 'type' })
      continue
    }
    const fc = find(line, '\\bFc\\s+#\\s*(k?Hz)')
    const gain = hasGain(kind) ? find(line, '\\bGain\\s+#\\s*dB')?.value : 0
    const octaves = find(line, '\\bBW\\s+Oct\\s+#')?.value
    const q =
      find(line, '\\bQ\\s+#')?.value ??
      (octaves ? Math.sqrt(2 ** octaves) / (2 ** octaves - 1) : USUAL_Q[kind])
    if (!fc || gain === undefined || q === undefined) {
      problems.push({ line: name, why: 'incomplete' })
      continue
    }
    if (bands.length >= MAX_BANDS) {
      left++
      continue
    }
    const hz = fc.unit!.toLowerCase() === 'khz' ? fc.value * 1000 : fc.value
    const fit = [clamp(hz, 20, 20_000), clamp(gain, -24, 24), clamp(q, 0.1, MAX_Q)] as const
    if (fit[0] !== hz || fit[1] !== gain || fit[2] !== q)
      problems.push({ line: name, why: 'limited' })
    bands.push({
      ...newBand(kind, round(fit[0], 1), round(fit[1], 2), round(fit[2], 2)),
      enabled: head[2]!.toUpperCase() === 'ON',
    })
  }
  if (left) problems.push({ line: String(left), why: 'many' })
  return { bands, preamp, problems }
}
