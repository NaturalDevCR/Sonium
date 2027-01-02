import { parse } from 'smol-toml'
import { expect, test } from 'vitest'
import { DEFAULTS, readTuning, removeStream, saveStream, saveTuning } from './config'

const FILE = `# My server
[server]
stream_port = 1710 # audio

[server.audio]
buffer_ms = 800   # Wi-Fi

[[streams]]
id = "radio"
source = "/tmp/a"   # the old one
sample_format = "44100:16:2"

# The kitchen
[[streams]]
id = "b"
source = "-"

[log]
level = "debug"
`

test('a new source is added without touching the rest', () => {
  const text = saveStream(FILE, null, { id: 'c', source: '/tmp/"c"', codec: 'flac', chunk_ms: 20 })
  expect(text).toContain('# My server')
  expect(text).toContain('# The kitchen')
  const streams = parse(text).streams as object[]
  expect(streams).toHaveLength(3)
  expect(streams[2]).toEqual({ id: 'c', source: '/tmp/"c"', codec: 'flac', chunk_ms: 20 })
  expect(parse(text).log).toEqual({ level: 'debug' })
})

test('editing a source keeps what the form does not know', () => {
  const text = saveStream(FILE, 'radio', { id: 'radio2', source: '-', codec: 'pcm' })
  expect((parse(text).streams as object[])[0]).toEqual({
    id: 'radio2',
    source: '-',
    codec: 'pcm',
    sample_format: '44100:16:2',
  })
  expect(text).toContain('# The kitchen')
  expect(text).toContain('# Wi-Fi')
})

test('a source can be removed, and an ID exists only once', () => {
  const text = removeStream(FILE, 'b')
  expect((parse(text).streams as { id: string }[]).map((s) => s.id)).toEqual(['radio'])
  expect(text).toContain('level = "debug"')
  expect(() => saveStream(FILE, null, { id: 'b', source: '-', codec: 'pcm' })).toThrow('duplicate')
  expect(() => saveStream(FILE, 'radio', { id: 'b', source: '-', codec: 'pcm' })).toThrow(
    'duplicate',
  )
})

test('an unusual but valid file is still saved correctly', () => {
  const inline = 'streams = [{ id = "a", source = "-" }]\n'
  const text = saveStream(inline, null, { id: 'b', source: '-', codec: 'pcm' })
  expect((parse(text).streams as { id: string }[]).map((s) => s.id)).toEqual(['a', 'b'])
  // Without any source in the file the server has one of its own, which has to stay.
  const first = parse(saveStream('', null, { id: 'b', source: '-', codec: 'pcm' })).streams
  expect((first as { id: string }[]).map((s) => s.id)).toEqual(['default', 'b'])
})

test('the latency settings are read with the defaults of the server', () => {
  expect(readTuning('')).toEqual(DEFAULTS)
  expect(DEFAULTS.audio.buffer_ms).toBe(200)
  expect(readTuning(FILE).audio).toEqual({ buffer_ms: 800, chunk_ms: 10, output_prefill_ms: 0 })
})

test('saving the latency settings keeps comments and replaces old names', () => {
  const tuning = readTuning(FILE)
  tuning.audio.buffer_ms = 1200
  tuning.transport.mode = 'rist'
  const text = saveTuning(FILE, tuning)
  expect(readTuning(text)).toEqual(tuning)
  expect(text).toContain('# The kitchen')
  expect((parse(text).server as { stream_port: number }).stream_port).toBe(1710)

  const old = '[server]\nbuffer_ms = 700\nauto_buffer = true\n'
  expect(readTuning(old).audio.buffer_ms).toBe(700)
  expect(readTuning(old).auto_buffer.enabled).toBe(true)
  const server = parse(saveTuning(old, readTuning(old))).server as Record<string, unknown>
  expect(server.buffer_ms).toBeUndefined()
  expect(server.auto_buffer).toMatchObject({ enabled: true })
})
