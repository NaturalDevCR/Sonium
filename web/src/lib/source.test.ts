import { expect, test } from 'vitest'
import { build, parse, TYPES } from './source'

test('every kind of source can be opened again as it was saved', () => {
  const values: Record<string, Record<string, string>> = {
    'ffmpeg-file': { path: '/music/a & b.mp3', loop: 'true', realtime: 'false' },
    'ffmpeg-radio': { url: 'http://radio/live?a=1&b=2%26', format: 'aac', reconnect: 'false' },
    'tcp-connect': { host: '192.168.1.5', port: '5000' },
    process: { binary: '/usr/bin/app', args: '--rate 48000 -q' },
    meta: { chain: 'radio/spotify' },
    airplay: { name: 'Sala & cocina' },
  }
  for (const type of TYPES) {
    const fields = Object.fromEntries(type.params.map((p) => [p.key, p.default]))
    Object.assign(fields, values[type.id])
    const uri = build(type.id, fields)
    // MPD is a named pipe as well.
    const id = type.id === 'mpd' ? 'mpd' : type.id
    expect(parse(uri), uri).toEqual({ type: id, fields })
  }
})

test('builds what the server expects', () => {
  expect(build('stdin', {})).toBe('-')
  expect(
    build('ffmpeg-radio', { url: 'http://r/?a=1&b=2', reconnect: 'true', format: 'auto' }),
  ).toBe(
    'pipe:///usr/bin/ffmpeg?-reconnect&1&-reconnect_streamed&1&-i&http://r/?a=1%26b=2&-f&s16le&-ar&48000&-ac&2&-',
  )
  expect(build('tcp-connect', { host: '', port: '4953' })).toBe('')
})

test('an address that no form can show stays as it is', () => {
  const custom = 'pipe:///usr/bin/ffmpeg?-i&/a.mp3&-af&volume=2&-f&s16le&-ar&48000&-ac&2&-'
  expect(parse(custom)).toBeNull()
  expect(parse('tcp://0.0.0.0:4953?mode=server')).toBeNull()
  // The form always asks for these, so another rate must not be lost.
  expect(parse('pipe:///opt/ffmpeg/ffmpeg?-re&-i&/a.mp3&-f&s16le&-ar&48000&-ac&2&-')).toBeNull()
})
