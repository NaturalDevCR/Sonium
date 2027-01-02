import { expect, test } from 'vitest'
import type { Client, Group, Stream } from './api'
import { apply, empty, groupVolumes, syncState, zoneStream } from './model'

const client = (id: string, more: Partial<Client> = {}) =>
  ({
    id,
    hostname: id,
    status: 'connected',
    group_id: 'g',
    volume: 50,
    muted: false,
    ...more,
  }) as Client
const group: Group = { id: 'g', name: 'G', stream_id: 's', client_ids: ['a', 'b'] }
const stream = (id: string, more: Partial<Stream> = {}) =>
  ({ id, status: 'playing', ...more }) as Stream

function data() {
  const d = empty()
  d.clients = [client('a'), client('b')]
  d.groups = [{ ...group }]
  d.streams = [stream('s')]
  return d
}

test('events change what they name', () => {
  const d = data()
  apply(d, { type: 'volume_changed', client_id: 'a', volume: 7, muted: true })
  apply(d, { type: 'client_disconnected', client_id: 'b' })
  apply(d, { type: 'client_connected', client: client('c') })
  apply(d, { type: 'group_created', group: { ...group, id: 'h', client_ids: [] } })
  apply(d, { type: 'client_group_changed', client_id: 'a', group_id: 'h' })
  expect(d.clients.map((c) => [c.id, c.status, c.volume, c.muted, c.group_id])).toEqual([
    ['a', 'connected', 7, true, 'h'],
    ['b', 'disconnected', 50, false, 'g'],
    ['c', 'connected', 50, false, 'g'],
  ])
  expect(d.groups.map((g) => g.client_ids)).toEqual([['b', 'c'], ['a']])
  apply(d, { type: 'client_deleted', client_id: 'b' })
  expect(d.groups[0]!.client_ids).toEqual(['c'])
})

test('a report of the processing goes to its speaker', () => {
  const d = data()
  const report = { revision: 2, active: true, latency_us: 5146, sample_rate: 48_000 }
  apply(d, {
    type: 'client_dsp_changed',
    client_id: 'b',
    dsp: { supported: true, enabled: true, report },
  })
  expect(d.clients[1]!.dsp.report).toEqual(report)
})

test('a zone shows a playback only if all its speakers take part', () => {
  const d = data()
  apply(d, { type: 'stream_added', stream: stream('p', { temporary: true }) })
  apply(d, { type: 'client_playback_changed', client_id: 'a', playback_id: 'p' })
  expect(d.streams.map((s) => s.id)).toEqual(['s'])
  expect(zoneStream(d, d.groups[0]!)?.id).toBe('s')
  apply(d, { type: 'client_playback_changed', client_id: 'b', playback_id: 'p' })
  expect(zoneStream(d, d.groups[0]!)?.id).toBe('p')
  apply(d, { type: 'stream_removed', stream_id: 'p' })
  expect(zoneStream(d, d.groups[0]!)?.id).toBe('s')
})

test('the volume of a zone keeps the balance of its speakers', () => {
  expect(groupVolumes([20, 60], 20)).toEqual([10, 30])
  expect(groupVolumes([20, 60], 70)).toEqual([60, 80])
  expect(groupVolumes([20, 60], 100)).toEqual([100, 100])
  expect(groupVolumes([20, 60], 40)).toEqual([20, 60])
  expect(groupVolumes([0, 0], 30)).toEqual([30, 30])
})

test('sync is judged by skew and playout error', () => {
  expect(syncState(null)).toBe('unknown')
  const health = (skew: number, p95: number) =>
    syncState({ sync_error_to_group_us: skew, playout_error_us_p95: p95 } as never)
  expect(health(-500, 100)).toBe('good')
  expect(health(-5_000, 100)).toBe('fair')
  expect(health(0, 9_000)).toBe('poor')
})
