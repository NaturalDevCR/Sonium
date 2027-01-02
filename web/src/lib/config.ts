/** Changes `sonium.toml` without losing the comments and settings that the forms do not know. */

import { parse, stringify, type TomlTable, type TomlValue } from 'smol-toml'
import type { TransportMode } from './api'
import { sameSettings as same } from './sound'

export interface StreamForm {
  id: string
  display_name?: string
  source: string
  codec: string
  buffer_ms?: number
  chunk_ms?: number
  idle_timeout_ms?: number
  silence_on_idle?: boolean
}
/** What the form decides. Without a value the setting is removed. */
const STREAM_KEYS = [
  'id',
  'display_name',
  'source',
  'codec',
  'buffer_ms',
  'chunk_ms',
  'idle_timeout_ms',
  'silence_on_idle',
]

export interface Tuning {
  audio: { buffer_ms: number; chunk_ms: number; output_prefill_ms: number }
  auto_buffer: {
    enabled: boolean
    min_ms: number
    max_ms: number
    step_up_ms: number
    step_down_ms: number
    cooldown_ms: number
  }
  transport: { mode: TransportMode; udp_port: number }
}

/** What the server uses for settings that are not in the file. */
export const DEFAULTS: Tuning = {
  audio: { buffer_ms: 200, chunk_ms: 10, output_prefill_ms: 0 },
  auto_buffer: {
    enabled: false,
    min_ms: 20,
    max_ms: 3000,
    step_up_ms: 120,
    step_down_ms: 40,
    cooldown_ms: 8000,
  },
  transport: { mode: 'tcp', udp_port: 0 },
}

const isTable = (v: TomlValue | undefined): v is TomlTable =>
  !!v && typeof v === 'object' && !Array.isArray(v) && !(v instanceof Date)
const line = (key: string, value: TomlValue) => stringify({ [key]: value }).trim()

/** The lines of the table behind a header, without the comments of the next one. */
function block(lines: string[], header: RegExp, index = 0): [number, number] | null {
  let start = -1
  for (const [i, text] of lines.entries()) if (header.test(text) && index-- === 0) start = i + 1
  if (start < 0) return null
  let end = start
  while (end < lines.length && !/^\s*\[/.test(lines[end]!)) end++
  while (end > start && /^\s*(#.*)?$/.test(lines[end - 1]!)) end--
  return [start, end]
}

/** Lines whose value did not change stay, with their comments. */
function update(lines: string[], before: TomlTable, after: TomlTable): string[] {
  const rest = { ...after }
  const kept = lines.flatMap((text) => {
    const key = /^\s*([\w-]+)\s*=/.exec(text)?.[1]
    if (!key || !(key in before)) return text
    const value = rest[key]
    delete rest[key]
    if (value === undefined) return []
    return same(value, before[key]) ? text : line(key, value)
  })
  return [...kept, ...Object.entries(rest).map(([key, value]) => line(key, value))]
}

/** The careful way of writing a change. The simple one always works, but drops the comments. */
function write(expected: TomlTable, careful: () => string): string {
  try {
    const text = careful()
    if (same(parse(text), expected)) return text
  } catch {
    // An unusual file.
  }
  return stringify(expected)
}

const HEADER = /^\s*\[\[\s*streams\s*\]\]/

function streamsOf(config: TomlTable): TomlTable[] {
  return (config.streams as TomlTable[] | undefined) ?? [{ id: 'default', source: '-' }]
}

export function saveStream(text: string, original: string | null, form: StreamForm): string {
  const config = parse(text)
  const streams = streamsOf(config)
  const index = original === null ? -1 : streams.findIndex((s) => s.id === original)
  if (streams.some((s, i) => i !== index && s.id === form.id)) throw new Error('duplicate')
  const before = streams[index] ?? {}
  const others = Object.entries(before).filter(([key]) => !STREAM_KEYS.includes(key))
  const wanted = Object.entries(form).filter(([, value]) => value !== undefined)
  const after: TomlTable = Object.fromEntries([...wanted, ...others])
  const list = index < 0 ? [...streams, after] : streams.with(index, after)

  return write({ ...config, streams: list }, () => {
    const added = config.streams ? [after] : list
    if (index < 0 || !config.streams)
      return [text.trimEnd(), ...added.map((s) => `[[streams]]\n${stringify(s).trim()}`)]
        .filter(Boolean)
        .join('\n\n')
        .concat('\n')
    const lines = text.split('\n')
    const [start, end] = block(lines, HEADER, index)!
    lines.splice(start, end - start, ...update(lines.slice(start, end), before, after))
    return lines.join('\n')
  })
}

export function removeStream(text: string, id: string): string {
  const config = parse(text)
  const streams = streamsOf(config)
  const index = streams.findIndex((s) => s.id === id)
  if (index < 0) return text
  return write({ ...config, streams: streams.toSpliced(index, 1) }, () => {
    const lines = text.split('\n')
    const [start, end] = block(lines, HEADER, index)!
    lines.splice(start - 1, end - start + 1)
    return lines.join('\n')
  })
}

/** Names from before the settings had tables of their own. */
const OLD: Record<string, [keyof Tuning, string]> = {
  buffer_ms: ['audio', 'buffer_ms'],
  chunk_ms: ['audio', 'chunk_ms'],
  output_prefill_ms: ['audio', 'output_prefill_ms'],
  auto_buffer: ['auto_buffer', 'enabled'],
  auto_buffer_min_ms: ['auto_buffer', 'min_ms'],
  auto_buffer_max_ms: ['auto_buffer', 'max_ms'],
  auto_buffer_step_up_ms: ['auto_buffer', 'step_up_ms'],
  auto_buffer_step_down_ms: ['auto_buffer', 'step_down_ms'],
  auto_buffer_cooldown_ms: ['auto_buffer', 'cooldown_ms'],
}

export function readTuning(text: string): Tuning {
  const server = parse(text).server
  const tuning = structuredClone(DEFAULTS)
  if (!isTable(server)) return tuning
  for (const [name, [table, key]] of Object.entries(OLD))
    if (server[name] !== undefined && !isTable(server[name]))
      Object.assign(tuning[table], { [key]: server[name] })
  for (const table of ['audio', 'auto_buffer', 'transport'] as const)
    if (isTable(server[table])) Object.assign(tuning[table], server[table])
  return tuning
}

export function saveTuning(text: string, tuning: Tuning): string {
  const config = parse(text)
  const before = isTable(config.server) ? config.server : {}
  const plain = Object.fromEntries(
    Object.entries(before).filter(([key, value]) => !(key in OLD) || isTable(value)),
  )
  const tables = Object.entries(tuning) as [string, TomlTable][]
  return write({ ...config, server: { ...plain, ...Object.fromEntries(tables) } }, () => {
    const lines = text.trimEnd().split('\n')
    const replace = (name: string, old: TomlTable, next: TomlTable) => {
      const found = block(
        lines,
        new RegExp(`^\\s*\\[\\s*${name.replace('.', '\\s*\\.\\s*')}\\s*\\]`),
      )
      if (found)
        lines.splice(found[0], found[1] - found[0], ...update(lines.slice(...found), old, next))
      else if (Object.keys(next).length)
        lines.push('', `[${name}]`, ...Object.entries(next).map(([key, value]) => line(key, value)))
    }
    const flat = (table: TomlTable) =>
      Object.fromEntries(Object.entries(table).filter(([, value]) => !isTable(value)))
    replace('server', flat(before), flat(plain))
    for (const [name, table] of tables) {
      const old = before[name]
      replace(`server.${name}`, isTable(old) ? old : {}, table)
    }
    return lines.join('\n') + '\n'
  })
}
