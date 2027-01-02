import { expect, test } from 'vitest'
import type { DspPreset, DspSettings } from './api'
import { matching, withSound } from './sound'

const settings = (gain: number, mode: 'stereo' | 'left') =>
  ({ bypass: false, preamp: { gain_db: gain }, speaker: { channel_mode: mode } }) as DspSettings
const preset = (id: string, gain: number) =>
  ({ id, settings: settings(gain, 'stereo') }) as DspPreset

test('a preset changes the sound but not the speaker', () => {
  const mine = { ...settings(0, 'left'), bypass: true }
  const next = withSound(mine, settings(5, 'stereo'))
  expect(next).toEqual({ ...settings(5, 'left'), bypass: true })
})

test('recognizes the preset in use, whatever the speaker needs', () => {
  const presets = [preset('a', 1), preset('b', 2)]
  expect(matching(presets, settings(2, 'left'))?.id).toBe('b')
  expect(matching(presets, settings(3, 'left'))).toBeUndefined()
})
