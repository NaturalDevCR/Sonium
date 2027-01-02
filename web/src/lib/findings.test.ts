import { readFileSync } from 'node:fs'
import { expect, test } from 'vitest'
import { explain, FINDINGS, verdict } from './findings'
import type { Finding, SpeakerCheck } from './api'

const finding = (code: string, evidence: Finding['evidence'] = {}) =>
  ({
    code,
    severity: 'warning',
    subject: { kind: 'speaker', id: 'a', name: 'Kitchen' },
    evidence,
  }) as Finding

const english = (text: readonly [string, string]) => text[0]
const spanish = (text: readonly [string, string]) => text[1]

test('everything the server can find has a text in both languages', () => {
  const server = readFileSync('../crates/control/src/diagnostics.rs', 'utf8').split(
    '// ── Support reports',
  )[0]!
  const codes = [...server.matchAll(/"([a-z]+(?:_[a-z]+)+)"/g)]
    .map((m) => m[1]!)
    .filter((code) =>
      /^(late_audio|device_slow|out_of_sync|unstable|dsp_failed|client_|source_|zone_|disk_|restart_|restore_)/.test(
        code,
      ),
    )
  expect(new Set(codes)).toEqual(new Set(Object.keys(FINDINGS)))
  for (const { title, why } of Object.values(FINDINGS))
    for (const text of [...title, ...why]) expect(text).not.toBe('')
})

test('a text contains the measurements and nothing that is missing', () => {
  const late = finding('late_audio', {
    bad_intervals: 15,
    intervals: 60,
    jitter_ms: 300,
    buffer_ms: 1000,
    others_fine: 2,
  })
  const text = explain(late, english)
  expect(text).toContain('25')
  expect(text).toContain('300')
  for (const code of Object.keys(FINDINGS))
    for (const language of [english, spanish])
      expect(explain(finding(code), language)).not.toMatch(/undefined|null|NaN|[{}]/)
})

test('an unknown finding of a later server is shown as it is', () => {
  expect(explain(finding('moon_phase'), english)).toBe('moon_phase')
})

test('the verdict of a check', () => {
  const speaker = (intervals: number, late = 0) =>
    ({ connected: true, intervals, late_intervals: late, device_intervals: 0 }) as SpeakerCheck
  expect(verdict([], [])).toBe('silent')
  expect(verdict([speaker(0), speaker(0)], [])).toBe('silent')
  expect(verdict([speaker(30), speaker(30, 1)], [])).toBe('good')
  expect(verdict([speaker(30)], [finding('late_audio')])).toBe('bad')
  // Something wrong explains the silence.
  expect(verdict([speaker(0)], [finding('source_failing')])).toBe('bad')
})
