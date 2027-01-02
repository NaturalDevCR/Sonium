import type { Client, Event, Group, HealthReport, Stream } from './api'

/** What the interface knows about the server. */
export interface Data {
  clients: Client[]
  groups: Group[]
  /** The sources that a zone can play. */
  streams: Stream[]
  /** What other applications play on some speakers, by ID. */
  playbacks: Record<string, Stream>
  /** Level of every stream in dB. */
  levels: Record<string, number>
  uptime: number
}

export const empty = (): Data => ({
  clients: [],
  groups: [],
  streams: [],
  playbacks: {},
  levels: {},
  uptime: 0,
})

export function load(d: Data, clients: Client[], groups: Group[], streams: Stream[]) {
  d.clients = clients
  d.groups = groups
  d.streams = streams.filter((s) => !s.temporary)
  d.playbacks = Object.fromEntries(streams.filter((s) => s.temporary).map((s) => [s.id, s]))
}

function moveTo(d: Data, client: string, group: string) {
  for (const g of d.groups) {
    const listed = g.client_ids.includes(client)
    if (g.id === group && !listed) g.client_ids.push(client)
    else if (g.id !== group && listed) g.client_ids = g.client_ids.filter((id) => id !== client)
  }
}

export function apply(d: Data, e: Event) {
  const client = 'client_id' in e ? d.clients.find((c) => c.id === e.client_id) : undefined
  const group = 'group_id' in e ? d.groups.find((g) => g.id === e.group_id) : undefined
  const stream =
    'stream_id' in e
      ? (d.playbacks[e.stream_id] ?? d.streams.find((s) => s.id === e.stream_id))
      : undefined
  switch (e.type) {
    case 'client_connected': {
      const i = d.clients.findIndex((c) => c.id === e.client.id)
      if (i < 0) d.clients.push(e.client)
      else d.clients[i] = e.client
      // A new speaker, or one that came back to another zone.
      moveTo(d, e.client.id, e.client.group_id)
      break
    }
    case 'client_disconnected':
      if (client) client.status = 'disconnected'
      break
    case 'client_deleted':
      d.clients = d.clients.filter((c) => c.id !== e.client_id)
      for (const g of d.groups) g.client_ids = g.client_ids.filter((id) => id !== e.client_id)
      break
    case 'client_renamed':
      if (client) client.display_name = e.display_name || null
      break
    case 'volume_changed':
      if (client) Object.assign(client, { volume: e.volume, muted: e.muted })
      break
    case 'latency_changed':
      if (client) client.latency_ms = e.latency_ms
      break
    case 'client_observability_changed':
      if (!client) break
      client.observability_enabled = e.enabled
      if (!e.enabled) client.health = null
      break
    case 'client_group_changed':
      if (client) client.group_id = e.group_id
      moveTo(d, e.client_id, e.group_id)
      break
    case 'client_playback_changed':
      if (client) client.playback_id = e.playback_id
      break
    case 'client_dsp_changed':
      if (client) client.dsp = e.dsp
      break
    case 'client_health':
      if (client) client.health = e.health
      break
    case 'group_created':
      if (!d.groups.some((g) => g.id === e.group.id)) d.groups.push(e.group)
      break
    case 'group_deleted':
      d.groups = d.groups.filter((g) => g.id !== e.group_id)
      break
    case 'group_renamed':
      if (group) group.name = e.name
      break
    case 'group_stream_changed':
      if (group) group.stream_id = e.stream_id
      break
    case 'stream_status':
      if (stream) Object.assign(stream, { status: e.status, recovery: e.recovery ?? null })
      break
    case 'stream_metadata':
      if (stream) stream.metadata = e.metadata
      break
    case 'stream_eq_changed':
      if (stream) Object.assign(stream, { eq_bands: e.eq_bands, eq_enabled: e.enabled })
      break
    case 'stream_added':
      if (e.stream.temporary) d.playbacks[e.stream.id] = e.stream
      break
    case 'stream_removed':
      delete d.playbacks[e.stream_id]
      break
    case 'stream_level':
      d.levels[e.stream_id] = e.rms_db
      break
    case 'heartbeat':
      d.uptime = e.uptime_s
  }
}

export const online = (c: Client | undefined): c is Client => c?.status === 'connected'

export const members = (d: Data, group: Group): Client[] =>
  group.client_ids.flatMap((id) => d.clients.find((c) => c.id === id) ?? [])

/** What a zone plays: the playback that all its connected speakers share, or else its source. */
export function zoneStream(d: Data, group: Group): Stream | undefined {
  const [first, ...others] = members(d, group).filter(online)
  const id = first?.playback_id
  const shared = id && others.every((c) => c.playback_id === id) ? d.playbacks[id] : undefined
  return shared ?? d.streams.find((s) => s.id === group.stream_id)
}

export const mean = (volumes: number[]) =>
  volumes.length ? volumes.reduce((a, b) => a + b, 0) / volumes.length : 0

/** Moves the volumes of a zone together, so that their mean becomes `target`. */
export function groupVolumes(volumes: number[], target: number): number[] {
  const now = mean(volumes)
  return volumes.map((v) =>
    Math.round(
      target > now ? v + ((target - now) / (100 - now)) * (100 - v) : (v * target) / (now || 1),
    ),
  )
}

export type Sync = 'good' | 'fair' | 'poor' | 'unknown'

export function syncState(h: HealthReport | null | undefined): Sync {
  if (!h) return 'unknown'
  const skew = Math.abs(h.sync_error_to_group_us ?? 0)
  const error = h.playout_error_us_p95 ?? 0
  if (skew <= 2_000 && error <= 2_000) return 'good'
  return skew <= 10_000 && error <= 5_000 ? 'fair' : 'poor'
}
