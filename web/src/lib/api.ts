/**
 * Sonium REST API client.
 *
 * All functions target the same origin as the web UI (i.e. the sonium-server
 * control port).  During development the Vite proxy forwards `/api` to
 * `http://localhost:1711`.
 */

const BASE = '/api';

// ── Auth token ────────────────────────────────────────────────────────────

let _token: string | null = null;
export function setApiToken(t: string | null) { _token = t; }

let _onUnauthorized: (() => void) | null = null;
export function setUnauthorizedHandler(handler: (() => void) | null) {
  _onUnauthorized = handler;
}

let _onError: ((msg: string) => void) | null = null;
export function setErrorHandler(handler: ((msg: string) => void) | null) {
  _onError = handler;
}

function handleUnauthorized() {
  _onUnauthorized?.();
}

function emitError(msg: string) {
  _onError?.(msg);
}

function authHeaders(): Record<string, string> {
  return _token ? { Authorization: `Bearer ${_token}` } : {};
}

// ── Types ─────────────────────────────────────────────────────────────────

export interface UserView {
  id:       string;
  username: string;
  role:     'admin' | 'operator' | 'viewer';
}

export type ClockMode = 'native' | 'system' | 'ptp_software' | 'ptp_hardware';

export interface HealthReport {
  underrun_count:   number;
  overrun_count:    number;
  stale_drop_count: number;
  buffer_depth_ms:  number;
  jitter_ms:        number;
  latency_ms:       number;
  output_buffer_ms?: number;
  jitter_buffer_chunks?: number;
  target_playout_latency_ms?: number;
  callback_starvation_count?: number;
  audio_callback_xrun_count?: number;
  rtp_packets_received?: number;
  rtp_sequence_gaps?: number;
  rtp_decode_error_count?: number;
  rtp_concealed_packets?: number;
  drift_drop_count?: number;
  drift_dup_count?: number;
  arq_nacks_sent?: number;
  arq_retransmit_received?: number;
  arq_fec_recovered?: number;
  // Phase A sync/observability fields (all optional for wire-compat).
  clock_offset_us?: number;
  group_offset_us?: number;
  total_offset_us?: number;
  output_latency_us?: number;
  playout_error_us_p50?: number;
  playout_error_us_p95?: number;
  playout_error_us_p99?: number;
  callback_xrun_us_p99?: number;
  sync_error_to_group_us?: number;
  resample_ratio_ppm_commanded?: number;
  resample_ratio_ppm_applied?: number;
  arq_fec_combined_recovery_pct?: number;
  clock_uncertainty_us?: number | null;
  audio_device_drift_ppm?: number | null;
  playout_deadline_misses?: number | null;
  effective_clock_mode?: ClockMode | null;
  group_comparison_error_us?: number | null;
  playout_sampled?: boolean | null;
}

export type SyncState = 'sync_ok' | 'sync_degraded' | 'sync_unstable' | 'sync_unknown';

export function hasPlayoutSamples(h?: HealthReport | null): boolean {
  if (!h) return false;
  return h.playout_sampled ?? [h.playout_error_us_p50, h.playout_error_us_p95, h.playout_error_us_p99]
    .some(error => error != null && error > 0);
}

export function syncStateFromHealth(h?: HealthReport | null): SyncState {
  const groupError = h?.group_comparison_error_us;
  const p95 = hasPlayoutSamples(h) ? h?.playout_error_us_p95 : undefined;
  if (groupError == null && p95 == null) return 'sync_unknown';
  const absGroupError = Math.abs(groupError ?? 0);
  if (absGroupError <= 2_000 && (p95 ?? 0) <= 2_000) return 'sync_ok';
  if (absGroupError <= 10_000 && (p95 ?? 0) <= 5_000) return 'sync_degraded';
  return 'sync_unstable';
}

export interface Client {
  id:               string;
  hostname:         string;
  display_name?:    string | null;
  observability_enabled: boolean;
  client_name:      string;
  os:               string;
  arch:             string;
  remote_addr:      string;
  volume:           number;
  muted:            boolean;
  latency_ms:       number;
  group_id:         string;
  status:           'connected' | 'disconnected';
  connected_at:     string;
  protocol_version: number;
  health?:          HealthReport | null;
}

export interface Group {
  id:         string;
  name:       string;
  stream_id:  string;
  client_ids: string[];
}

export type FilterType = 'peaking' | 'high_pass' | 'low_pass' | 'low_shelf' | 'high_shelf' | 'notch';

export interface EqBand {
  filter_type: FilterType;
  freq_hz:     number;
  gain_db:     number;
  q:           number;
  slope_db_per_oct?: number;
  enabled:     boolean;
}

export type StreamStatus = 'playing' | 'idle' | 'recovering' | 'error';

export interface StreamRecovery {
  attempt: number;
  retry_in_ms: number;
}

export interface Stream {
  id:           string;
  display_name?: string | null;
  codec:        string;
  format:       string;
  source:       string;
  buffer_ms:    number;
  buffer_ms_overridden?: boolean;
  chunk_ms:     number;
  chunk_ms_overridden?: boolean;
  idle_timeout_ms?: number | null;
  silence_on_idle: boolean;
  status:       StreamStatus;
  recovery?:    StreamRecovery | null;
  eq_bands?:    EqBand[];
  eq_enabled?:  boolean;
}

export interface ScanResult {
  addr:      string;
  port:      number;
  is_sonium: boolean;
}

export interface ServerStatus {
  version:  string;
  uptime_s: number;
  clients:  number;
  groups:   number;
  streams:  number;
  clock?: ClockStatus | null;
}

export interface ClockStatus {
  configured_mode: ClockMode;
  effective_mode: ClockMode | null;
  state: 'native' | 'synchronized' | 'holdover' | 'unavailable';
  recovery: 'normal' | 'fallback' | 'qualifying' | 'waiting';
  recovering_mode?: ClockMode | null;
  providers: {
    mode: ClockMode;
    authorized: boolean;
    status: 'available' | 'unavailable' | 'unsupported' | 'unchecked';
    warning?: string | null;
  }[];
  interface?: string | null;
  configured_phc?: string | null;
  phc_device?: string | null;
  ptp_domain?: number | null;
  grandmaster?: string | null;
  hardware_timestamping?: boolean | null;
  offset_us?: number | null;
  uncertainty_us?: number | null;
  drift_ppm?: number | null;
  frequency_correction_ppm?: number | null;
  last_sync_age_ms?: number | null;
  holdover_ms?: number | null;
  path_delay_ns?: number | null;
  fallback_history: { at_ms: number; from: ClockMode; to: ClockMode }[];
  warning?: string | null;
  fallback_total: number;
  discontinuities_total: number;
}

export interface DependencyInfo {
  id:           string;
  label:        string;
  binary:       string;
  installed:    boolean;
  version?:     string | null;
  purpose:      string;
  install_hint?: string | null;
  update_hint?:  string | null;
  remove_hint?:  string | null;
}

export interface SystemInfo {
  os:              string;
  arch:            string;
  audio_stack:     string[];
  package_manager?: string | null;
  dependencies:    DependencyInfo[];
}

export interface DependencyActionResult {
  command: string;
  success: boolean;
  status?: number | null;
  stdout: string;
  stderr: string;
}

export interface SystemLogOptions {
  since?: '1h' | '2h' | '6h' | '12h' | '24h' | 'all';
  lines?: number;
}

export interface RestartResponse {
  message: string;
}

export type TransportMode = 'tcp' | 'rtp_udp' | 'rist' | 'quic_dgram';

export interface TransportResponse {
  mode: TransportMode;
  server_udp_port: number;
}

export interface ConfigReloadReport {
  added:            string[];
  removed:          string[];
  restarted:        string[];
  unchanged:        string[];
  restart_required: string[];
}

export interface ProfileValues {
  clock_mode: string;
  fallback: string[];
  transport: string;
  buffer_ms: number;
  chunk_ms: number;
  output_prefill_ms: number;
  auto_buffer: boolean;
  auto_buffer_step_down_ms?: number;
  strict_clock: boolean;
  strict_transport: boolean;
}

export interface ProfileSelection {
  name: string;
  version: number;
  allow_experimental: boolean;
}

export interface ProfileSummary {
  name: string;
  label: string;
  description: string;
  latency_target_ms: [number, number] | null;
  clock_mode: string | null;
  transport: string | null;
  experimental: boolean;
}

export interface ProfileEffective {
  clock_mode: ClockMode | null;
  transport: string | null;
  observed_clients: number;
  max_device_latency_ms: number | null;
  max_playout_error_p95_ms: number | null;
}

export interface ProfileCatalog {
  version: number;
  profiles: ProfileSummary[];
  running: ProfileValues | null;
  running_selection?: ProfileSelection | null;
  effective?: ProfileEffective | null;
}

export interface ProfilePreviewRequest {
  config: string;
  profile?: ProfileSelection;
}

export interface ProfilePreview {
  draft: string;
  selection: ProfileSelection | null;
  status: 'available' | 'available_with_warnings' | 'experimental' | 'unsupported' | 'degraded';
  valid: boolean;
  values: ProfileValues | null;
  overrides: string[];
  warnings: string[];
  recommendation: { name: string; reason: string } | null;
  requires_restart: boolean;
  effective?: ProfileEffective | null;
  latency_target_ms?: [number, number] | null;
}

export type ProfileDocumentEdit =
  | { action: 'create'; name: string; base: string }
  | { action: 'duplicate' | 'rename'; source: string; name: string }
  | { action: 'import'; name: string; definition: string }
  | { action: 'export'; name: string };

export interface ProfileDocumentResult {
  draft: string;
  exported: string | null;
}

export type Event =
  | { type: 'client_connected';    client: Client }
  | { type: 'client_disconnected'; client_id: string }
  | { type: 'client_deleted';      client_id: string }
  | { type: 'client_renamed';      client_id: string; display_name: string }
  | { type: 'volume_changed';      client_id: string; volume: number; muted: boolean }
  | { type: 'latency_changed';     client_id: string; latency_ms: number }
  | { type: 'client_observability_changed'; client_id: string; enabled: boolean }
  | { type: 'client_group_changed';client_id: string; group_id: string }
  | { type: 'group_created';       group: Group }
  | { type: 'group_deleted';       group_id: string }
  | { type: 'group_renamed';       group_id: string; name: string }
  | { type: 'group_stream_changed';group_id: string; stream_id: string }
  | { type: 'stream_status';       stream_id: string; status: StreamStatus; recovery?: StreamRecovery | null }
  | { type: 'heartbeat';           uptime_s: number }
  | { type: 'stream_level';        stream_id: string; rms_db: number }
  | { type: 'stream_eq_changed';   stream_id: string; eq_bands: EqBand[]; enabled: boolean }
  | { type: 'client_health';       client_id: string; health: HealthReport }
  | { type: 'transport_mode_changed'; mode: TransportMode; server_udp_port: number };

interface WsTicketResponse {
  ticket: string;
}

// ── HTTP helpers ──────────────────────────────────────────────────────────

type GetOptions = Pick<RequestInit, 'signal' | 'cache'> & { quiet?: boolean };

async function get<T>(path: string, { quiet, ...options }: GetOptions = {}): Promise<T> {
  const r = await fetch(`${BASE}${path}`, { ...options, headers: authHeaders() });
  if (r.status === 401) handleUnauthorized();
  if (!r.ok) {
    const msg = `${path}: ${r.status} ${r.statusText}`;
    if (!quiet) emitError(msg);
    throw new Error(msg);
  }
  return parseJson<T>(r, `GET ${path}`);
}

async function getText(path: string, { allowMissing = false } = {}): Promise<string> {
  const r = await fetch(`${BASE}${path}`, { headers: authHeaders() });
  if (r.status === 401) handleUnauthorized();
  if (allowMissing && r.status === 404) return '';
  if (!r.ok) throw new Error(`GET ${path}: ${r.status}`);
  return r.text();
}

async function patch(path: string, body: unknown): Promise<void> {
  const r = await fetch(`${BASE}${path}`, {
    method: 'PATCH',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(body),
  });
  if (r.status === 401) handleUnauthorized();
  if (!r.ok) {
    const msg = `${path}: ${r.status} ${r.statusText}`;
    emitError(msg);
    throw new Error(msg);
  }
}

async function post<T>(path: string, body: unknown, signal?: AbortSignal): Promise<T> {
  const r = await fetch(`${BASE}${path}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(body),
    signal,
  });
  if (r.status === 401) handleUnauthorized();
  if (!r.ok) {
    const body = await r.text().catch(() => '');
    let msg = body || `POST ${path}: ${r.status}`;
    try {
      const parsed = JSON.parse(body);
      if (parsed?.message) msg = parsed.message;
    } catch {
      // Plain text errors are fine.
    }
    throw new Error(msg);
  }
  return parseJson<T>(r, `POST ${path}`);
}

async function parseJson<T>(response: Response, label: string): Promise<T> {
  const contentType = response.headers.get('content-type') || '';
  if (!contentType.includes('application/json')) {
    const body = await response.text();
    throw new Error(`${label}: expected JSON, got ${contentType || 'unknown content type'} (${body.slice(0, 80)})`);
  }
  return response.json();
}

async function put(path: string, body: string, contentType = 'text/plain'): Promise<void> {
  const r = await fetch(`${BASE}${path}`, {
    method: 'PUT',
    headers: { 'Content-Type': contentType, ...authHeaders() },
    body,
  });
  if (r.status === 401) handleUnauthorized();
  if (!r.ok) throw new Error(`PUT ${path}: ${r.status}`);
}

async function del(path: string): Promise<void> {
  const r = await fetch(`${BASE}${path}`, { method: 'DELETE', headers: authHeaders() });
  if (r.status === 401) handleUnauthorized();
  if (!r.ok) throw new Error(`DELETE ${path}: ${r.status}`);
}

/** POST plain text body; returns the error message on 4xx/5xx, null on success. */
async function postText(path: string, body: string): Promise<string | null> {
  const r = await fetch(`${BASE}${path}`, {
    method: 'POST',
    headers: { 'Content-Type': 'text/plain', ...authHeaders() },
    body,
  });
  if (r.status === 401) { handleUnauthorized(); return null; }
  if (!r.ok) return r.text();
  return null;
}

// ── API functions ─────────────────────────────────────────────────────────

export const api = {
  status:      (signal?: AbortSignal)                       => get<ServerStatus>('/status', { signal, cache: 'no-store', quiet: true }),
  clients:     ()                                           => get<Client[]>('/clients'),
  groups:      ()                                           => get<Group[]>('/groups'),
  streams:     ()                                           => get<Stream[]>('/streams'),

  setVolume:   (id: string, volume: number, muted: boolean) =>
    patch(`/clients/${id}/volume`, { volume, muted }),

  setLatency:  (id: string, latency_ms: number) =>
    patch(`/clients/${id}/latency`, { latency_ms }),

  setObservability: (id: string, enabled: boolean) =>
    patch(`/clients/${id}/observability`, { enabled }),

  setGroup:    (client_id: string, group_id: string) =>
    patch(`/clients/${client_id}/group`, { group_id }),

  setClientName: (id: string, display_name: string | null) =>
    patch(`/clients/${id}/name`, { display_name }),

  setEq:       (id: string, bands: EqBand[], enabled: boolean) =>
    patch(`/streams/${id}/eq`, { bands, enabled }),

  deleteClient: (id: string) => del(`/clients/${id}`),

  createGroup: (name: string, stream_id: string) =>
    post<{ id: string }>('/groups', { name, stream_id }),

  deleteGroup: (id: string)                              => del(`/groups/${id}`),

  renameGroup: (id: string, name: string) =>
    patch(`/groups/${id}`, { name }),

  setGroupStream: (group_id: string, stream_id: string) =>
    patch(`/groups/${group_id}/stream`, { stream_id }),

  // ── Transport ──────────────────────────────────────────────────────────
  transport: () => get<TransportResponse>('/server/transport'),
  setTransport: (mode: TransportMode) => patch('/server/transport', { mode }),

  // ── Users ───────────────────────────────────────────────────────────────
  users: () => get<UserView[]>('/users'),

  createUser: (username: string, password: string, role: UserView['role']) =>
    post<UserView>('/users', { username, password, role }),

  updateUser: (id: string, data: Partial<{ password: string; role: UserView['role'] }>) =>
    put(`/users/${id}`, JSON.stringify(data), 'application/json'),

  deleteUser: (id: string) => del(`/users/${id}`),

  // ── Config ──────────────────────────────────────────────────────────────
  configRaw:      (options?: { allowMissing?: boolean }) => getText('/config/raw', options),
  saveConfigRaw:  (toml: string) => put('/config/raw', toml, 'text/plain'),
  validateConfig: (toml: string) => postText('/config/validate', toml),
  reloadConfig:   ()             => post<ConfigReloadReport>('/config/reload', {}),
  profiles: (signal?: AbortSignal) =>
    get<ProfileCatalog>('/config/profiles', { signal, quiet: true, cache: 'no-store' }),
  previewProfile: (request: ProfilePreviewRequest, signal?: AbortSignal) =>
    post<ProfilePreview>('/config/profiles/preview', request, signal),
  editProfileDocument: (request: { config: string; edit: ProfileDocumentEdit }, signal?: AbortSignal) =>
    post<ProfileDocumentResult>('/config/profiles/document', request, signal),

  // ── Discovery ───────────────────────────────────────────────────────────
  scanSubnet: (cidr: string, port = 1710) =>
    get<ScanResult[]>(`/discover/scan?cidr=${encodeURIComponent(cidr)}&port=${port}`),
  localSubnet: () => get<{ cidr: string | null }>('/discover/local-subnet'),

  // ── Auth ────────────────────────────────────────────────────────────────
  logout: () => post<void>('/auth/logout', {}),

  // ── System ──────────────────────────────────────────────────────────────
  systemInfo: () => get<SystemInfo>('/system/info'),
  systemLogs: (options: SystemLogOptions = {}) => {
    const params = new URLSearchParams();
    if (options.since) params.set('since', options.since);
    if (options.lines) params.set('lines', String(options.lines));
    const query = params.toString();
    return getText(`/system/logs${query ? `?${query}` : ''}`);
  },
  restartServer: () => post<RestartResponse>('/system/restart', {}),
  dependencyAction: (id: string, action: 'install' | 'update' | 'remove') =>
    post<DependencyActionResult>(`/system/dependencies/${id}/${action}`, {}),
};

// ── WebSocket event stream ─────────────────────────────────────────────────

export function subscribeEvents(
  onEvent: (e: Event) => void,
  onClose?: () => void,
): () => void {
  const protocol = location.protocol === 'https:' ? 'wss' : 'ws';
  let ws: WebSocket | null = null;
  let cancelled = false;

  void (async () => {
    try {
      const { ticket } = await post<WsTicketResponse>('/events/ticket', {});
      if (cancelled) return;

      ws = new WebSocket(`${protocol}://${location.host}/api/events`, ticket);
      ws.onmessage = (msg) => {
        try {
          onEvent(JSON.parse(msg.data) as Event);
        } catch {
          console.warn('Failed to parse event:', msg.data);
        }
      };
      ws.onclose = () => onClose?.();
      ws.onerror = (e) => console.error('WS error', e);
    } catch (error) {
      if (!cancelled) {
        console.error('WS ticket error', error);
        onClose?.();
      }
    }
  })();

  return () => {
    cancelled = true;
    ws?.close();
  };
}
