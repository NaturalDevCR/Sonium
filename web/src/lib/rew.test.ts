import { expect, test } from 'vitest'
import { parseFilters } from './rew'

test('reads the filter settings file of REW', () => {
  const { bands, preamp, problems } = parseFilters(`Filter Settings file

Room EQ V5.20
Dated: 01-Jan-2026
Equaliser: Generic
Filter  1: ON  PK       Fc    63.0 Hz  Gain  -5.0 dB  Q  4.00
Filter  2: ON  LS       Fc   105,5 Hz  Gain   3.0 dB
Filter  3: OFF HP       Fc    1.2 kHz
Filter  4: ON  None
Filter  5: ON  PK       Fc   1000 Hz  Gain  2.0 dB  BW Oct 1.0`)
  expect(problems).toEqual([])
  expect(preamp).toBeUndefined()
  expect(bands.map(({ dynamic, ...b }) => b)).toEqual([
    { enabled: true, kind: 'bell', freq: 63, gain_db: -5, q: 4 },
    { enabled: true, kind: 'low_shelf', freq: 105.5, gain_db: 3, q: 0.71 },
    { enabled: false, kind: 'high_pass', freq: 1200, gain_db: 0, q: 0.71 },
    { enabled: true, kind: 'bell', freq: 1000, gain_db: 2, q: 1.41 },
  ])
  expect(bands[0]!.dynamic.enabled).toBe(false)
})

test('reads Equalizer APO files', () => {
  const { bands, preamp } = parseFilters(
    'Preamp: -6.5 dB\r\nFilter: ON HSC Fc 8000 Hz Gain 4 dB Q 0.5\r\nFilter: ON AP Fc 90 Hz Q 2',
  )
  expect(preamp).toBe(-6.5)
  expect(bands.map((b) => [b.kind, b.freq, b.q])).toEqual([
    ['high_shelf', 8000, 0.5],
    ['all_pass', 90, 2],
  ])
})

test('tells what it had to leave out', () => {
  const { bands, problems } = parseFilters(
    [
      'Channel: L',
      'Filter 1: ON Modal Fc 50 Hz Gain -3 dB Q 5',
      'Filter 2: ON PK Gain -3 dB Q 5',
      'Filter 3: ON PK Fc 12 Hz Gain -40 dB Q 90',
      ...Array.from({ length: 21 }, (_, i) => `Filter ${i + 4}: ON PK Fc 100 Hz Gain 1 dB Q 1`),
    ].join('\n'),
  )
  expect(bands).toHaveLength(20)
  expect(bands[0]).toMatchObject({ freq: 20, gain_db: -24, q: 30 })
  expect(problems).toEqual([
    { line: 'Channel: L', why: 'channel' },
    { line: 'Filter 1', why: 'type' },
    { line: 'Filter 2', why: 'incomplete' },
    { line: 'Filter 3', why: 'limited' },
    { line: '2', why: 'many' },
  ])
})
