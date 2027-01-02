# Web UI

Sonium ships a built-in web UI served directly from the control port (`1711`).
No separate process, no separate install.

## Technology stack

| Layer | Choice |
|---|---|
| Framework | Svelte 5 with runes, no router or store library |
| Build | Vite, output embedded into the server with `rust-embed` |
| Styles | Tailwind CSS 4; colors are variables in `app.css`, for the light and the dark theme |
| Editor | CodeMirror for `sonium.toml`, loaded only on that page |
| Tests | Vitest for the logic, `svelte-check` for types |

The design and the audio components (equalizer graph, spectra, meters) come from
[RustyCast](https://github.com/NaturalDevCR/rustycast) (MIT).

## Project layout

```
web/src/
  App.svelte          Login, first password or the application
  app.css             Theme and shared classes
  lib/
    api.ts            REST client and the types of the server
    live.svelte.ts    WebSocket connection, state and levels
    model.ts          How events change the state
    eq.ts             Frequency responses, as in the client
    rew.ts            Import from Room EQ Wizard and Equalizer APO
    source.ts         Forms for sources and the addresses they make
    config.ts         Changes sonium.toml and keeps its comments
    texts.ts          Every text, in English and Spanish
  ui/                 Components
  pages/              One file per page
```

## Pages

| Address | For | Content |
|---|---|---|
| `/` | everybody | Zones: what plays, source, volumes, speakers |
| `/speakers`, `/speakers/{id}` | everybody, changes from operator | Names, latency correction, and the [sound](./dsp.md) of each speaker |
| `/matrix` | operator | Zones and sources in one table |
| `/sources` | operator, changes from admin | Sources and their equalizer |
| `/sync` | operator | How exactly the speakers play together |
| `/settings/…` | admin | System, diagnostics, backups, latency, users, configuration file, log |

## Live state

`live.svelte.ts` opens the WebSocket, loads the state over REST, and then applies
the events that arrived in the meantime and all later ones. The server sends a
heartbeat every five seconds; after twelve seconds of silence, or when the
connection closes, the UI connects again and loads everything anew.

Changes to the sound of a speaker are sent while somebody makes them, one request
at a time, and only the newest state counts. Changes during an interruption are
sent when the connection returns.

## Development

```bash
cd web
pnpm install
pnpm dev           # proxies /api to a server on localhost:1711
pnpm test          # logic
pnpm check         # types
pnpm build         # web/dist, which the server embeds when it is compiled
```

`SONIUM_URL=http://server:1711 pnpm dev` uses another server. Every text needs
both languages; the type check fails without.
