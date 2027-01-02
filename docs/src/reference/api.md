# REST Control API

The Sonium server exposes a REST + WebSocket API on port `1711` (configurable
via `control_port` in `server.toml`).  The built-in web UI is served from the
same port.

## Base URL

```
http://<server-host>:1711/api
```

## Authentication

No authentication by default.  Token-based auth is planned for Fase 10.

---

## Endpoints

### Server status

#### `GET /api/status`

```json
{
  "version":  "0.1.0",
  "uptime_s": 3600,
  "streams":  1,
  "clients":  3,
  "groups":   1
}
```

---

### Streams

#### `GET /api/streams`

```json
[
  {
    "id":     "default",
    "codec":  "opus",
    "format": "48000Hz/16bit/2ch",
    "status": "playing"
  }
]
```

`status` is one of `"playing"`, `"idle"`, `"recovering"`, `"error"`.
`metadata` is present when the current song is known (see below).

#### `PUT /api/streams/{id}/metadata`

Publish what a stream is playing. Requires the `operator` or `admin` role. The
web UI and the Home Assistant media players show it.

```json
{
  "title":       "So What",
  "artist":      "Miles Davis",
  "album":       "Kind of Blue",
  "artwork_url": "https://example.com/kind-of-blue.jpg",
  "duration_ms": 562000,
  "position_ms": 1500
}
```

Every field is optional and each request replaces everything sent before, so
include all known fields. Texts are limited to 512 characters; `artwork_url`
must be an `http(s)://` URL that browsers on your network can open.
`position_ms` is the position at the time of the request: publish it again after
a seek, a pause or a resume.

The server answers `204`, `400` for invalid values or `404` for an unknown stream,
and adds `position_updated_at` to what it returns. Metadata is kept in memory
only, and it is cleared when the server or the stream restarts. Publish to the
real source: a `meta://` stream shows the metadata of its active source.

#### `DELETE /api/streams/{id}/metadata`

Clear it, for example when playback ends. Returns `204`.

---

### Clients

#### `GET /api/clients`

Returns all known clients (connected and disconnected).

```json
[
  {
    "id":               "living-room-pi-1",
    "hostname":         "living-room-pi",
    "client_name":      "Living Room",
    "os":               "linux",
    "arch":             "aarch64",
    "remote_addr":      "192.168.1.42:12345",
    "volume":           85,
    "muted":            false,
    "latency_ms":       0,
    "group_id":         "default",
    "status":           "connected",
    "connected_at":     "2024-11-01T12:00:00Z",
    "protocol_version": 2,
    "dsp": {
      "supported": true,
      "enabled":   true,
      "report":    { "revision": 3, "active": true, "latency_us": 5146, "sample_rate": 48000 }
    }
  }
]
```

#### `PATCH /api/clients/{id}/volume`

Set volume (0–100) and mute state.

```json
{ "volume": 75, "muted": false }
```

Returns `204 No Content`.

#### `PATCH /api/clients/{id}/latency`

Set client-side playout latency in milliseconds.

```json
{ "latency_ms": 150 }
```

Returns `204 No Content`.

#### `PATCH /api/clients/{id}/group`

Move a client to a different group.

```json
{ "group_id": "kitchen" }
```

Returns `204 No Content`.

#### `GET /api/clients/{id}/dsp`

The [speaker processing](../architecture/dsp.md) of a client: the same object as
in the list, plus the complete `settings`.

#### `PUT /api/clients/{id}/dsp`

Replace it. Settings that are left out get their default value. Returns the
result like `GET`, or `400` with the name of a setting that is out of range.

```json
{
  "enabled": true,
  "settings": {
    "eq": { "bands": [
      { "enabled": true, "kind": "bell", "freq": 63, "gain_db": -5, "q": 4 }
    ] },
    "speaker": { "crossover": { "high_pass": { "enabled": true, "freq": 80, "slope_db_per_oct": 24 } } }
  }
}
```

#### `GET /api/dsp/presets`

The presets: `[{ "id": "bar", "name": "Bar", "builtin": true, "settings": { … } }]`.
They hold a sound, not what belongs to a loudspeaker: keep `speaker` and
`bypass` of the client when you apply one.

#### `POST /api/dsp/presets`

Save `{ "name": "Evening", "settings": { … } }`. An own preset with the same
name is replaced. Returns the preset.

#### `DELETE /api/dsp/presets/{id}`

Delete an own preset. Returns `204 No Content`.

Band kinds: `bell`, `low_shelf`, `high_shelf`, `notch`, `low_pass`, `high_pass`
and `all_pass`. `supported` is `false` for clients older than this feature; the
settings are kept until an updated one connects.

---

### Groups

#### `GET /api/groups`

```json
[
  {
    "id":         "default",
    "name":       "default",
    "stream_id":  "default",
    "client_ids": ["living-room-pi-1", "bookshelf-pi-1"]
  }
]
```

#### `POST /api/groups`

Create a new group.

```json
{ "name": "Kitchen", "stream_id": "default" }
```

Returns `201 Created` with:

```json
{ "id": "3f2a…" }
```

An empty name returns `400`, an unknown stream `404`.

#### `DELETE /api/groups/{id}`

Delete a group.  The built-in `"default"` group cannot be deleted.

Returns `204 No Content`.

#### `PATCH /api/groups/{id}/stream`

Assign a stream to a group.

```json
{ "stream_id": "spotify" }
```

Returns `204 No Content`.

---

## Real-time WebSocket events

Connect to `ws://<server>:1711/api/events` to receive real-time push
notifications whenever state changes.  The web UI uses this endpoint to update
without polling.

Events are not repeated, so load the current state again after every
reconnection. The server closes the connection of a client that falls too far
behind, for the same reason.

Events are newline-delimited JSON objects with a `type` discriminant:

### Client events

```json
{ "type": "client_connected",    "client": { …full Client object… } }
{ "type": "client_disconnected", "client_id": "living-room-pi-1" }
{ "type": "volume_changed",      "client_id": "living-room-pi-1", "volume": 80, "muted": false }
{ "type": "latency_changed",     "client_id": "living-room-pi-1", "latency_ms": 50 }
{ "type": "client_dsp_changed",  "client_id": "living-room-pi-1", "dsp": { "supported": true, "enabled": true, "report": null } }
{ "type": "client_group_changed","client_id": "living-room-pi-1", "group_id": "kitchen" }
```

### Group events

```json
{ "type": "group_created",       "group": { …full Group object… } }
{ "type": "group_deleted",       "group_id": "kitchen" }
{ "type": "group_stream_changed","group_id": "kitchen", "stream_id": "spotify" }
```

### Levels of the speaker processing

A client measures only while somebody watches. To watch one, send a message over
the same WebSocket; `null` stops it, and so does closing the connection:

```json
{ "type": "watch_dsp", "client_id": "living-room-pi-1" }
```

About twelve times a second, when the audio they describe is heard, there is
then an event for this connection alone:

```json
{ "type": "dsp_meters", "client_id": "living-room-pi-1",
  "meters": { "input_peak_db": -19.0, "output_peak_db": -14.4, "momentary_lufs": -21.6,
              "short_term_lufs": -21.6, "agc_gain_db": 6.0, "eq_change_db": [0], "eq_level_db": [-38.2],
              "band_reduction_db": [0, 0.3, 0.8, 1.5], "limiter_reduction_db": 0 },
  "spectrum": { "input": [-62.5, …], "output": [-60.0, …], …, "correlation": 0.9 } }
```

Each spectrum has 121 points from 20 Hz to 20 kHz on a logarithmic scale.
Without audio there are no events. Repeat the message after a new connection.

### Stream events

```json
{ "type": "stream_status",   "stream_id": "default", "status": "playing" }
{ "type": "stream_metadata", "stream_id": "default", "metadata": { "title": "So What", "artist": "Miles Davis" } }
{ "type": "stream_metadata", "stream_id": "default", "metadata": null }
```

### Heartbeat

Sent every 5 seconds:

```json
{ "type": "heartbeat", "uptime_s": 3600 }
```

---

## mDNS discovery

The server advertises itself on the local network via mDNS so clients can
find it without manual configuration.  Three service types are announced:

| Service type | Port | Purpose |
|---|---|---|
| `_sonium._tcp` | `1710` | Sonium audio stream protocol |
| `_sonium-http._tcp` | `1711` | Web UI + REST API |
| `_snapcast._tcp` | configurable | Only when `snapcast_compat = true` — lets legacy Snapcast clients discover this server |

The TXT record includes `version=<server-version>`.

---

## Subnet scanner

mDNS does not cross subnets or VLANs. `GET /api/discover/scan` looks for hosts
that accept TCP connections on the audio port instead:

```
GET /api/discover/scan?cidr=10.0.1.0/24&port=1710
```

Returns `200 OK` with the hosts that answered. A `/16` (65 534 hosts) is the
largest range; a larger or malformed one returns `400`.

## One-shot media (announcements / TTS / URLs)

Requires the `operator` or `admin` role (`GET` needs `viewer`). The server must
have `ffmpeg` installed.

| Method | Path | Description |
| --- | --- | --- |
| `POST` | `/api/media/play` | Body `{"url": "http(s)://…", "client_ids": [], "group_ids": [], "volume": 0-100?, "mode": "duck"\|"replace"?, "duck_db": -60..0?, "attack_ms": ≤5000?, "release_ms": ≤10000?}` → `202` with `{id, url, client_ids, volume, mode, started_at}` |
| `GET` | `/api/media` | Active media playbacks |
| `DELETE` | `/api/media/{id}` | Stop one; clients return to their group stream |

`mode` defaults to `[announcements] mode` (`duck`): the music of the targets
keeps playing, lowered by `duck_db`, with the announcement mixed on top and no
interruption. `replace` silences the music instead. Only `http`/`https` URLs
are accepted (`400` otherwise); unknown clients or
groups return `404`. Playback starts once the first audio is decoded (a failing
URL never interrupts current playback), then the targets switch to a temporary
synchronized stream with an optional temporary volume and switch back after the
audio and their buffer have played out. A newer request supersedes an older one
per client, and `PATCH /api/groups/{id}/stream` interrupts media on that group.
WebSocket events: `media_started {media}` and `media_finished {media_id, client_ids}`.

## Backups

Requires the `admin` role. A backup is one JSON file with the configuration,
the saved state (zones, speakers, sound) and the users.

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/backups` | `{backups, pending, last}`: newest first, what the next start restores, and how the last restore went |
| `POST` | `/api/backups` | Create one now → `201` |
| `POST` | `/api/backups/import` | The body is a downloaded backup → `201`, or `422` if it is not one |
| `GET` | `/api/backups/{id}?users=true` | Download it. Without `users=true` the accounts are left out |
| `GET` | `/api/backups/{id}/preview` | What restoring would change: `[{part, changed, changes, error?}]` |
| `POST` | `/api/backups/{id}/restore` | Body `{"parts": ["config", "zones", "sound", "users"]}` → `202`. Happens at the next start |
| `DELETE` | `/api/backups/restore` | Do not restore after all → `204` |
| `DELETE` | `/api/backups/{id}` | Delete it → `204` |

Restoring `users` ends all sessions.

## Diagnostics

Requires the `admin` role.

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/diagnostics` | `{window_s, findings, speakers}` about the last 10 minutes |
| `GET` | `/api/diagnostics/zones/{id}?seconds=60` | `{findings, speakers}` of one zone and a shorter time |
| `POST` | `/api/diagnostics/clicks` | Body `{"client_ids": ["…"], "volume": 0-100?}`: one click per second, twelve times, in place of the music → `201`. Stop it with `DELETE /api/media/{id}` |
| `GET` | `/api/diagnostics/report` | A file for support, without passwords, keys, addresses or log |

A finding is `{code, severity, subject: {kind, id, name}, evidence}`, where the
evidence are the measurements that led to it. Codes: `late_audio`,
`device_slow`, `out_of_sync`, `unstable_connection`, `dsp_failed`,
`client_outdated`, `source_interrupted`, `source_failing`,
`source_program_missing`, `source_not_permitted`, `source_path_missing`,
`zone_without_source`, `disk_low`, `restart_pending`, `restore_rolled_back`.
Causes are likely, not certain. The history is in memory and begins again when
the server restarts.

## Playbacks (music from other applications)

An application such as Music Assistant can play its own music on any set of
clients. Unlike one-shot media, a playback is a full source: announcements play
on top of it, and clients can join or leave without interrupting the others.
Zones are not changed; when the playback ends, its clients return to the source
of their group. Writing requires the `operator` or `admin` role (`GET` needs
`viewer`) and the server must have `ffmpeg` installed.

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/playbacks` | Active playbacks |
| `POST` | `/api/playbacks` | Body `{"url": "http(s)://…", "client_ids": ["…"], "name": "…"?}` → `202` with `{id, name, url, client_ids, status, elapsed_ms}` |
| `PATCH` | `/api/playbacks/{id}/clients` | Body `{"add": [], "remove": []}` → `204` |
| `DELETE` | `/api/playbacks/{id}` | Stop it → `204` |

`status` is `starting` until the first audio is decoded; until then the clients
keep playing what they did, so a failing URL interrupts nothing. `elapsed_ms` is
how much listeners have heard: `null` while starting, and negative while the
first audio is still buffered. A client plays one playback at a time: a newer
one takes it over once it has audio. Choosing a source for a group
(`PATCH /api/groups/{id}/stream`) takes its clients out of their playback, and a
playback without clients ends.

The audio travels on a temporary stream with the ID of the playback
(`"temporary": true` in `GET /api/streams`), which cannot be selected as the
source of a group. Use `PUT /api/streams/{id}/metadata` to publish what it
plays. `playback_id` in `GET /api/clients` tells which playback a client plays.

WebSocket events: `stream_added {stream}`, `playback_started {playback}`,
`client_playback_changed {client_id, playback_id}` (`null` when the client
returned to its group), `playback_finished {playback_id, error?}` and
`stream_removed {stream_id}`. At the end, `playback_finished` comes before the
clients return.

`PATCH /api/clients/{id}/latency` semantics (0.1.93+): positive `latency_ms`
makes the client play earlier (delay = `buffer_ms − latency_ms`), matching
Snapcast.

