/** The REST API of the server, and what its event stream sends. */

// ── Types ─────────────────────────────────────────────────────────────────

export type Role = 'admin' | 'operator' | 'viewer'

export interface UserView {
  id: string
  username: string
  role: Role
  must_change_password: boolean
}

export interface HealthReport {
  underrun_count: number
  overrun_count: number
  stale_drop_count: number
  buffer_depth_ms: number
  jitter_ms: number
  latency_ms: number
  output_buffer_ms?: number
  jitter_buffer_chunks?: number
  target_playout_latency_ms?: number
  callback_starvation_count?: number
  audio_callback_xrun_count?: number
  rtp_packets_received?: number
  rtp_sequence_gaps?: number
  rtp_decode_error_count?: number
  rtp_concealed_packets?: number
  drift_drop_count?: number
  drift_dup_count?: number
  arq_nacks_sent?: number
  arq_retransmit_received?: number
  arq_fec_recovered?: number
  // Phase A sync/observability fields (all optional for wire-compat).
  clock_offset_us?: number
  group_offset_us?: number
  total_offset_us?: number
  output_latency_us?: number
  playout_error_us_p50?: number
  playout_error_us_p95?: number
  playout_error_us_p99?: number
  callback_xrun_us_p99?: number
  sync_error_to_group_us?: number
  resample_ratio_ppm_commanded?: number
  resample_ratio_ppm_applied?: number
  arq_fec_combined_recovery_pct?: number
}

export interface Client {
  id: string
  hostname: string
  display_name?: string | null
  observability_enabled: boolean
  client_name: string
  os: string
  arch: string
  remote_addr: string
  volume: number
  muted: boolean
  latency_ms: number
  group_id: string
  status: 'connected' | 'disconnected'
  connected_at: string
  protocol_version: number
  health?: HealthReport | null
  /** Playback (and temporary stream) this client plays instead of its zone's source. */
  playback_id?: string | null
  dsp: ClientDsp
}

export interface Group {
  id: string
  name: string
  stream_id: string
  client_ids: string[]
}

export type FilterType = 'peaking' | 'high_pass' | 'low_pass' | 'low_shelf' | 'high_shelf' | 'notch'

export interface EqBand {
  filter_type: FilterType
  freq_hz: number
  gain_db: number
  q: number
  slope_db_per_oct?: number
  enabled: boolean
}

export type StreamStatus = 'playing' | 'idle' | 'recovering' | 'error'

export interface StreamRecovery {
  attempt: number
  retry_in_ms: number
}

/** What a stream is playing, if a source or integration published it. */
export interface StreamMetadata {
  title?: string
  artist?: string
  album?: string
  artwork_url?: string
  duration_ms?: number
  /** Position at `position_updated_at`; it advances while the stream plays. */
  position_ms?: number
  position_updated_at?: string
}

export interface Stream {
  id: string
  display_name?: string | null
  codec: string
  format: string
  source: string
  buffer_ms: number
  buffer_ms_overridden?: boolean
  chunk_ms: number
  chunk_ms_overridden?: boolean
  idle_timeout_ms?: number | null
  silence_on_idle: boolean
  status: StreamStatus
  recovery?: StreamRecovery | null
  metadata?: StreamMetadata | null
  eq_bands?: EqBand[]
  eq_enabled?: boolean
  /** Carries the playback of another application; not selectable as a source. */
  temporary?: boolean
}

export interface ScanResult {
  addr: string
  port: number
  is_sonium: boolean
}

export interface ServerStatus {
  version: string
  uptime_s: number
  clients: number
  groups: number
  streams: number
}

export interface DependencyInfo {
  id: string
  label: string
  binary: string
  installed: boolean
  version?: string | null
  purpose: string
  install_hint?: string | null
  update_hint?: string | null
  remove_hint?: string | null
}

export interface SystemInfo {
  os: string
  arch: string
  audio_stack: string[]
  package_manager?: string | null
  dependencies: DependencyInfo[]
}

export interface DependencyActionResult {
  command: string
  success: boolean
  status?: number | null
  stdout: string
  stderr: string
}

export interface SystemLogOptions {
  since?: '1h' | '2h' | '6h' | '12h' | '24h' | 'all'
  lines?: number
}

export interface RestartResponse {
  message: string
}

export type TransportMode = 'tcp' | 'rtp_udp' | 'rist' | 'quic_dgram'

// ── Speaker processing ────────────────────────────────────────────────────

export type EqKind =
  'bell' | 'low_shelf' | 'high_shelf' | 'notch' | 'low_pass' | 'high_pass' | 'all_pass'

export interface EqDynamics {
  enabled: boolean
  range_db: number
  threshold_db: number
  attack_ms: number
  release_ms: number
}

export interface DspBand {
  enabled: boolean
  kind: EqKind
  freq: number
  gain_db: number
  q: number
  dynamic: EqDynamics
}

export interface CompBand {
  threshold_db: number
  ratio: number
  attack_ms: number
  release_ms: number
  makeup_db: number
}

export interface CrossoverSide {
  enabled: boolean
  freq: number
  slope_db_per_oct: number
}

export interface OutputChannel {
  trim_db: number
  delay_ms: number
  invert: boolean
  mute: boolean
}

export type ChannelMode = 'stereo' | 'mono' | 'left' | 'right' | 'swap'

export interface DspSettings {
  bypass: boolean
  high_pass: { enabled: boolean; freq: number }
  agc: {
    enabled: boolean
    target_lufs: number
    max_boost_db: number
    max_cut_db: number
    gate_lufs: number
    speed_db_per_sec: number
  }
  eq: { enabled: boolean; bands: DspBand[] }
  multiband: { enabled: boolean; crossovers: number[]; bands: CompBand[] }
  stereo: { enabled: boolean; width: number; mono_below_hz: number }
  preamp: { auto: boolean; gain_db: number }
  speaker: {
    channel_mode: ChannelMode
    crossover: { high_pass: CrossoverSide; low_pass: CrossoverSide }
    channels: [OutputChannel, OutputChannel]
  }
  limiter: { enabled: boolean; drive_db: number; ceiling_dbtp: number; release_ms: number }
}

/** What the speaker itself says about its processing. */
export interface DspReport {
  revision: number
  active: boolean
  latency_us: number
  sample_rate: number
  error?: string
}

export interface ClientDsp {
  /** As far as known from the last connection. */
  supported: boolean
  enabled: boolean
  report: DspReport | null
}

export interface DspPreset {
  id: string
  name: string
  builtin: boolean
  settings: DspSettings
}

export interface Meters {
  input_peak_db: number
  output_peak_db: number
  momentary_lufs: number
  short_term_lufs: number
  agc_gain_db: number
  eq_change_db: number[]
  eq_level_db: number[]
  band_reduction_db: number[]
  limiter_reduction_db: number
}

/** 121 levels each, evenly spaced from 20 Hz to 20 kHz on a logarithmic scale. */
export interface Spectrum {
  agc_input: number[]
  input: number[]
  eq_output: number[]
  multiband_output: number[]
  limiter_input: number[]
  mid: number[]
  side: number[]
  correlation: number | null
  output: number[]
}

// ── Backups ───────────────────────────────────────────────────────────────

export type BackupPart = 'config' | 'zones' | 'sound' | 'users'
export type BackupReason = 'daily' | 'manual' | 'before_change' | 'before_restore' | 'imported'

export interface Backup {
  id: string
  created_at: string
  reason: BackupReason
  sonium_version: string
  size: number
  parts: BackupPart[]
  zones: number | null
  speakers: number | null
}

export interface Backups {
  backups: Backup[]
  /** Will be restored when the server starts. */
  pending: { id: string; created_at: string; parts: BackupPart[] } | null
  last: {
    at: string
    outcome: 'restored' | 'rolled_back'
    backup_created_at: string
    parts: BackupPart[]
    error?: string
  } | null
}

export interface BackupChange {
  kind: 'added' | 'removed' | 'changed'
  what: 'setting' | 'source' | 'zone' | 'speaker' | 'source_eq' | 'preset' | 'user'
  name: string
  from?: string
  to?: string
  fields?: ('name' | 'source' | 'volume' | 'latency' | 'zone' | 'sound' | 'role' | 'password')[]
}

export interface PartPreview {
  part: BackupPart
  changed: boolean
  changes: BackupChange[]
  /** Why this part cannot be restored. */
  error?: string
}

// ── Diagnostics ───────────────────────────────────────────────────────────

export type FindingCode =
  | 'late_audio'
  | 'device_slow'
  | 'out_of_sync'
  | 'unstable_connection'
  | 'dsp_failed'
  | 'client_outdated'
  | 'source_interrupted'
  | 'source_failing'
  | 'source_program_missing'
  | 'source_not_permitted'
  | 'source_path_missing'
  | 'zone_without_source'
  | 'disk_low'
  | 'restart_pending'
  | 'restore_rolled_back'

export interface Finding {
  code: FindingCode
  severity: 'error' | 'warning'
  subject: { kind: 'server' | 'source' | 'zone' | 'speaker'; id: string; name: string }
  evidence: Record<string, string | number | boolean | null | undefined>
}

export interface SpeakerCheck {
  id: string
  name: string
  zone_id: string
  connected: boolean
  stream_id: string | null
  /** Reports with music, one every 2 seconds. */
  intervals: number
  late_intervals: number
  device_intervals: number
  jitter_ms: number
  lowest_queue_ms: number
  buffer_ms: number
  error_ms: number
  latency_ms: number
  dsp: boolean
}

export interface Diagnosis {
  findings: Finding[]
  speakers: SpeakerCheck[]
}

// ── Events ────────────────────────────────────────────────────────────────

export type Event =
  | { type: 'client_connected'; client: Client }
  | { type: 'client_disconnected'; client_id: string }
  | { type: 'client_deleted'; client_id: string }
  | { type: 'client_renamed'; client_id: string; display_name: string }
  | { type: 'volume_changed'; client_id: string; volume: number; muted: boolean }
  | { type: 'latency_changed'; client_id: string; latency_ms: number }
  | { type: 'client_observability_changed'; client_id: string; enabled: boolean }
  | { type: 'client_group_changed'; client_id: string; group_id: string }
  | { type: 'group_created'; group: Group }
  | { type: 'group_deleted'; group_id: string }
  | { type: 'group_renamed'; group_id: string; name: string }
  | { type: 'group_stream_changed'; group_id: string; stream_id: string }
  | {
      type: 'stream_status'
      stream_id: string
      status: StreamStatus
      recovery?: StreamRecovery | null
    }
  | { type: 'stream_metadata'; stream_id: string; metadata: StreamMetadata | null }
  | { type: 'stream_added'; stream: Stream }
  | { type: 'stream_removed'; stream_id: string }
  | { type: 'client_playback_changed'; client_id: string; playback_id: string | null }
  | { type: 'heartbeat'; uptime_s: number }
  | { type: 'stream_level'; stream_id: string; rms_db: number }
  | { type: 'stream_eq_changed'; stream_id: string; eq_bands: EqBand[]; enabled: boolean }
  | { type: 'client_dsp_changed'; client_id: string; dsp: ClientDsp }
  | { type: 'dsp_meters'; client_id: string; meters: Meters; spectrum: Spectrum | null }
  | { type: 'client_health'; client_id: string; health: HealthReport }
  | { type: 'transport_mode_changed'; mode: TransportMode; server_udp_port: number }

// ── HTTP ──────────────────────────────────────────────────────────────────

let token: string | null = null
let onUnauthorized = () => {}

export function setToken(value: string | null) {
  token = value
}

/** Called when the server no longer accepts the token. */
export function setUnauthorizedHandler(handler: () => void) {
  onUnauthorized = handler
}

/** A refusal of the server, or no answer at all with status 0. */
export class ApiError extends Error {
  status: number
  constructor(status: number, message: string) {
    super(message)
    this.status = status
  }
}

async function send(method: string, path: string, body?: unknown): Promise<Response> {
  const headers: Record<string, string> = {}
  if (token) headers.Authorization = `Bearer ${token}`
  if (body !== undefined)
    headers['Content-Type'] = typeof body === 'string' ? 'text/plain' : 'application/json'
  let response: Response
  try {
    response = await fetch(`/api${path}`, {
      method,
      headers,
      body: body === undefined || typeof body === 'string' ? body : JSON.stringify(body),
    })
  } catch {
    throw new ApiError(0, '')
  }
  if (response.ok) return response
  if (response.status === 401 && token) onUnauthorized()
  const text = await response.text().catch(() => '')
  let message = text
  try {
    message = JSON.parse(text)?.message ?? text
  } catch {
    // Most refusals are plain text.
  }
  throw new ApiError(response.status, message || `${response.status} ${response.statusText}`)
}

/** Downloads need the token as well, so a link is not enough. */
async function download(path: string, name: string) {
  const blob = await (await send('GET', path)).blob()
  const link = document.createElement('a')
  link.href = URL.createObjectURL(blob)
  link.download = name
  link.click()
  setTimeout(() => URL.revokeObjectURL(link.href), 60_000)
}
const json = async <T>(method: string, path: string, body?: unknown): Promise<T> =>
  (await send(method, path, body)).json()
const done = async (method: string, path: string, body?: unknown): Promise<void> => {
  await send(method, path, body)
}
const get = <T>(path: string) => json<T>('GET', path)
const getText = async (path: string) => (await send('GET', path)).text()
const post = <T>(path: string, body: unknown) => json<T>('POST', path, body)
const put = (path: string, body: unknown) => done('PUT', path, body)
const patch = (path: string, body: unknown) => done('PATCH', path, body)
const del = (path: string) => done('DELETE', path)
/** IDs are chosen by clients and may contain anything. */
const on = (kind: string, id: string) => `/${kind}/${encodeURIComponent(id)}`

// ── API functions ─────────────────────────────────────────────────────────

export const api = {
  status: () => get<ServerStatus>('/status'),
  clients: () => get<Client[]>('/clients'),
  groups: () => get<Group[]>('/groups'),
  streams: () => get<Stream[]>('/streams'),

  setVolume: (id: string, volume: number, muted: boolean) =>
    patch(on('clients', id) + '/volume', { volume, muted }),

  setLatency: (id: string, latency_ms: number) =>
    patch(on('clients', id) + '/latency', { latency_ms }),

  setGroup: (client_id: string, group_id: string) =>
    patch(on('clients', client_id) + '/group', { group_id }),

  setClientName: (id: string, display_name: string | null) =>
    patch(on('clients', id) + '/name', { display_name }),

  setEq: (id: string, bands: EqBand[], enabled: boolean) =>
    patch(on('streams', id) + '/eq', { bands, enabled }),

  deleteClient: (id: string) => del(on('clients', id)),

  createGroup: (name: string, stream_id: string) =>
    post<{ id: string }>('/groups', { name, stream_id }),

  deleteGroup: (id: string) => del(on('groups', id)),

  renameGroup: (id: string, name: string) => patch(on('groups', id), { name }),

  setGroupStream: (group_id: string, stream_id: string) =>
    patch(on('groups', group_id) + '/stream', { stream_id }),
  /** Return clients from another application's playback to their zone's source. */
  leavePlayback: (id: string, clientIds: string[]) =>
    patch(on('playbacks', id) + '/clients', { remove: clientIds }),

  // ── Users ───────────────────────────────────────────────────────────────
  users: () => get<UserView[]>('/users'),

  createUser: (username: string, password: string, role: UserView['role']) =>
    post<UserView>('/users', { username, password, role }),

  updateUser: (id: string, data: Partial<{ password: string; role: UserView['role'] }>) =>
    put(on('users', id), data),

  deleteUser: (id: string) => del(on('users', id)),

  // ── Config ──────────────────────────────────────────────────────────────
  /** The configuration file. Empty if there is none yet, because the server has defaults. */
  configText: () =>
    getText('/config/raw').catch((e: ApiError) => {
      if (e.status === 404) return ''
      throw e
    }),
  saveConfigRaw: (toml: string) => put('/config/raw', toml),

  // ── Discovery ───────────────────────────────────────────────────────────
  scanSubnet: (cidr: string, port = 1710) =>
    get<ScanResult[]>(`/discover/scan?cidr=${encodeURIComponent(cidr)}&port=${port}`),
  localSubnet: () => get<{ cidr: string | null }>('/discover/local-subnet'),

  // ── Auth ────────────────────────────────────────────────────────────────
  login: (username: string, password: string) =>
    post<{ token: string; user: UserView }>('/auth/login', { username, password }),
  me: () => get<UserView>('/auth/me'),
  logout: () => done('POST', '/auth/logout', {}),

  // ── Speaker processing ──────────────────────────────────────────────────
  dsp: (id: string) => get<ClientDsp & { settings: DspSettings }>(on('clients', id) + '/dsp'),
  setDsp: (id: string, enabled: boolean, settings: DspSettings) =>
    put(on('clients', id) + '/dsp', { enabled, settings }),
  dspPresets: () => get<DspPreset[]>('/dsp/presets'),
  saveDspPreset: (name: string, settings: DspSettings) =>
    post<DspPreset>('/dsp/presets', { name, settings }),
  deleteDspPreset: (id: string) => del(on('dsp/presets', id)),

  /** A short-lived permission to open the event stream. */
  ticket: () => post<{ ticket: string }>('/events/ticket', {}),

  // ── Backups ─────────────────────────────────────────────────────────────
  backups: () => get<Backups>('/backups'),
  createBackup: () => post<Backup>('/backups', {}),
  importBackup: (text: string) => post<Backup>('/backups/import', text),
  downloadBackup: (id: string, users: boolean) =>
    download(`${on('backups', id)}?users=${users}`, `sonium-backup-${id}.json`),
  previewBackup: (id: string) => get<PartPreview[]>(on('backups', id) + '/preview'),
  restoreBackup: (id: string, parts: BackupPart[]) =>
    done('POST', on('backups', id) + '/restore', { parts }),
  cancelRestore: () => del('/backups/restore'),
  deleteBackup: (id: string) => del(on('backups', id)),

  // ── Diagnostics ─────────────────────────────────────────────────────────
  diagnose: () => get<Diagnosis>('/diagnostics'),
  diagnoseZone: (id: string, seconds: number) =>
    get<Diagnosis>(`${on('diagnostics/zones', id)}?seconds=${seconds}`),
  playClicks: (client_ids: string[]) => post<{ id: string }>('/diagnostics/clicks', { client_ids }),
  stopMedia: (id: string) => del(on('media', id)),
  downloadReport: () =>
    download(
      '/diagnostics/report',
      `sonium-report-${new Date().toISOString().slice(0, 16).replace(/[-:]/g, '')}.json`,
    ),

  // ── System ──────────────────────────────────────────────────────────────
  systemInfo: () => get<SystemInfo>('/system/info'),
  systemLogs: (options: SystemLogOptions = {}) => {
    const params = new URLSearchParams()
    if (options.since) params.set('since', options.since)
    if (options.lines) params.set('lines', String(options.lines))
    const query = params.toString()
    return getText(`/system/logs${query ? `?${query}` : ''}`)
  },
  restartServer: () => post<RestartResponse>('/system/restart', {}),
  dependencyAction: (id: string, action: 'install' | 'update' | 'remove') =>
    post<DependencyActionResult>(`/system/dependencies/${id}/${action}`, {}),
}
