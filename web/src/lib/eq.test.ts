import { expect, test } from 'vitest'
import type { EqKind } from './api'
import { bandDb, fromSource, toSource } from './eq'

const band = (kind: EqKind, gain_db = 6) => ({ enabled: true, kind, freq: 1000, gain_db, q: 0.7 })

test('curves reach the gain where they should', () => {
  expect(bandDb(band('bell'), 1000)).toBeCloseTo(6, 3)
  expect(bandDb(band('bell'), 20)).toBeCloseTo(0, 1)
  expect(bandDb(band('low_shelf'), 20)).toBeCloseTo(6, 1)
  expect(bandDb(band('low_shelf'), 18_000)).toBeCloseTo(0, 1)
  expect(bandDb(band('low_shelf'), 1000)).toBeCloseTo(3, 1)
  expect(bandDb(band('high_shelf', -9), 18_000)).toBeCloseTo(-9, 0)
  expect(bandDb(band('high_shelf'), 20)).toBeCloseTo(0, 1)
  expect(bandDb(band('notch'), 1000)).toBeLessThan(-60)
  expect(bandDb({ ...band('bell'), enabled: false }, 1000)).toBe(0)
})

test('passes cut one side, and an all-pass leaves the level alone', () => {
  const q = Math.SQRT1_2
  expect(bandDb({ ...band('low_pass'), q }, 1000)).toBeCloseTo(-3, 1)
  expect(bandDb({ ...band('low_pass'), q }, 50)).toBeCloseTo(0, 1)
  expect(bandDb({ ...band('low_pass'), q }, 10_000)).toBeLessThan(-35)
  expect(bandDb({ ...band('high_pass'), q }, 100)).toBeCloseTo(-40, 0)
  expect(bandDb({ ...band('high_pass'), q }, 10_000)).toBeCloseTo(0, 1)
  for (const hz of [50, 900, 1000, 9000]) expect(bandDb(band('all_pass'), hz)).toBeCloseTo(0, 6)
})

test('only the equalizer of a source lets shelves overshoot', () => {
  const steep = { ...band('low_shelf'), q: 8 }
  expect(bandDb(steep, 700)).toBeLessThan(6)
  expect(bandDb({ ...steep, resonant: true }, 700)).toBeGreaterThan(8)
})

test('the sample rate of the speaker shapes the treble', () => {
  const treble = { ...band('bell'), freq: 16_000, q: 1 }
  expect(bandDb(treble, 20_000, 44_100)).not.toBeCloseTo(bandDb(treble, 20_000, 96_000), 1)
})

test('bands of a source survive the editor', () => {
  const bands = [
    {
      filter_type: 'peaking',
      freq_hz: 400,
      gain_db: -3,
      q: 2,
      slope_db_per_oct: 12,
      enabled: true,
    },
    {
      filter_type: 'high_pass',
      freq_hz: 80,
      gain_db: 0,
      q: 0.7,
      slope_db_per_oct: 48,
      enabled: false,
    },
  ] as const
  expect(bands.map((b) => toSource(fromSource(b)))).toEqual(bands)
  // Four filters in a row.
  const cut = { ...fromSource(bands[1]), enabled: true, q: Math.SQRT1_2 }
  expect(bandDb(cut, 80)).toBeCloseTo(-12, 0)
})
