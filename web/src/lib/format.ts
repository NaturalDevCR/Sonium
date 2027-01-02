/** 3:07 or 1:02:03 */
export function clock(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000))
  const two = (n: number) => String(n).padStart(2, '0')
  const h = Math.floor(s / 3600)
  const m = Math.floor(s / 60) % 60
  return h ? `${h}:${two(m)}:${two(s % 60)}` : `${m}:${two(s % 60)}`
}

/** 3 d 4 h, 4 h 12 min */
export function span(seconds: number): string {
  const minutes = Math.floor(seconds / 60)
  const days = Math.floor(minutes / 1440)
  const h = Math.floor(minutes / 60) % 24
  if (days) return `${days} d ${h} h`
  return h ? `${h} h ${minutes % 60} min` : `${minutes} min`
}

/** Times of the audio path, from microseconds. */
export function micros(us: number | null | undefined): string {
  if (us == null || !Number.isFinite(us)) return '–'
  return Math.abs(us) >= 1000 ? `${(us / 1000).toFixed(1)} ms` : `${Math.round(us)} µs`
}

export const clientName = (c: { display_name?: string | null; hostname: string; id: string }) =>
  c.display_name || c.hostname || c.id

export const streamName = (s: { display_name?: string | null; id: string }) =>
  s.display_name || s.id

/** In the time zone of the reader: 2 Jan 2027, 16:03 */
export const date = (time: string, language: string): string =>
  new Date(time).toLocaleString(language, { dateStyle: 'medium', timeStyle: 'short' })

export const kilobytes = (bytes: number): string =>
  bytes >= 1 << 20 ? `${(bytes / (1 << 20)).toFixed(1)} MB` : `${Math.ceil(bytes / 1024)} kB`
