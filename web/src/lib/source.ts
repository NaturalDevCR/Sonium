/** The kinds of sources that have a form, and the addresses that the server reads. */

/** In English and Spanish. */
export type Text = readonly [string, string]

export interface Param {
  key: string
  label: Text
  kind: 'text' | 'number' | 'switch' | 'choice'
  default: string
  required?: boolean
  hint?: Text
  placeholder?: string
  options?: readonly (readonly [string, Text])[]
}

export interface SourceType {
  id: string
  label: Text
  hint: Text
  params: readonly Param[]
}

const same = (text: string): Text => [text, text]
const port: Param = {
  key: 'port',
  label: ['Port', 'Puerto'],
  kind: 'number',
  default: '4953',
  required: true,
}
const program = (path: string): Param => ({
  key: 'binary',
  label: ['Program', 'Programa'],
  kind: 'text',
  default: path,
  required: true,
  placeholder: '/usr/bin/…',
})

export const TYPES: readonly SourceType[] = [
  {
    id: 'spotify',
    label: same('Spotify Connect'),
    hint: [
      'Shows up as a speaker in the Spotify app. Needs librespot.',
      'Aparece como un altavoz en la app de Spotify. Necesita librespot.',
    ],
    params: [
      {
        key: 'name',
        label: ['Name in the app', 'Nombre en la app'],
        kind: 'text',
        default: 'Sonium',
        required: true,
      },
      {
        key: 'bitrate',
        label: ['Quality', 'Calidad'],
        kind: 'choice',
        default: '320',
        options: [
          ['320', same('320 kbps')],
          ['160', same('160 kbps')],
          ['96', same('96 kbps')],
        ],
      },
      program('/usr/bin/librespot'),
    ],
  },
  {
    id: 'airplay',
    label: same('AirPlay'),
    hint: [
      'Receives audio from Apple devices. Needs shairport-sync.',
      'Recibe audio de dispositivos Apple. Necesita shairport-sync.',
    ],
    params: [
      {
        key: 'name',
        label: ['Name on the device', 'Nombre en el dispositivo'],
        kind: 'text',
        default: 'Sonium',
        required: true,
      },
      program('/usr/bin/shairport-sync'),
    ],
  },
  {
    id: 'ffmpeg-radio',
    label: ['Internet radio', 'Radio por internet'],
    hint: [
      'Any audio address: Icecast, SHOUTcast, HLS. Needs ffmpeg.',
      'Cualquier dirección de audio: Icecast, SHOUTcast, HLS. Necesita ffmpeg.',
    ],
    params: [
      {
        key: 'url',
        label: ['Address', 'Dirección'],
        kind: 'text',
        default: '',
        required: true,
        placeholder: 'https://…',
      },
      {
        key: 'format',
        label: ['Format', 'Formato'],
        kind: 'choice',
        default: 'auto',
        options: [
          ['auto', ['Automatic', 'Automático']],
          ['mp3', same('MP3')],
          ['aac', same('AAC')],
          ['ogg', same('Ogg')],
          ['flac', same('FLAC')],
        ],
      },
      {
        key: 'reconnect',
        label: ['Connect again after a drop', 'Reconectar si se corta'],
        kind: 'switch',
        default: 'true',
      },
    ],
  },
  {
    id: 'ffmpeg-file',
    label: ['File', 'Archivo'],
    hint: [
      'An audio file on the server. Needs ffmpeg.',
      'Un archivo de audio del servidor. Necesita ffmpeg.',
    ],
    params: [
      {
        key: 'path',
        label: ['File', 'Archivo'],
        kind: 'text',
        default: '',
        required: true,
        placeholder: '/music/album.flac',
      },
      { key: 'loop', label: ['Repeat', 'Repetir'], kind: 'switch', default: 'false' },
      {
        key: 'realtime',
        label: ['Read at playing speed', 'Leer a velocidad de reproducción'],
        kind: 'switch',
        default: 'true',
      },
    ],
  },
  {
    id: 'ffmpeg-pulse',
    label: same('PulseAudio / PipeWire'),
    hint: [
      'What a desktop or another program plays. Needs ffmpeg.',
      'Lo que suena en un escritorio u otro programa. Necesita ffmpeg.',
    ],
    params: [
      {
        key: 'source',
        label: ['Source', 'Origen'],
        kind: 'text',
        default: 'default',
        required: true,
        hint: [
          'List them with: pactl list short sources',
          'Ver la lista: pactl list short sources',
        ],
      },
    ],
  },
  {
    id: 'ffmpeg-alsa',
    label: same('ALSA'),
    hint: [
      'A sound card, line input or USB device. Needs ffmpeg.',
      'Una tarjeta de sonido, entrada de línea o dispositivo USB. Necesita ffmpeg.',
    ],
    params: [
      {
        key: 'device',
        label: ['Device', 'Dispositivo'],
        kind: 'text',
        default: 'default',
        required: true,
        hint: ['List them with: arecord -l', 'Ver la lista: arecord -l'],
      },
    ],
  },
  {
    id: 'ffmpeg-mac',
    label: ['macOS audio', 'Audio de macOS'],
    hint: [
      'The sound of a Mac through a virtual device such as BlackHole. Needs ffmpeg.',
      'El sonido de un Mac mediante un dispositivo virtual como BlackHole. Necesita ffmpeg.',
    ],
    params: [
      {
        key: 'device',
        label: ['Device', 'Dispositivo'],
        kind: 'text',
        default: 'BlackHole 2ch',
        required: true,
      },
    ],
  },
  {
    id: 'mpd',
    label: same('MPD'),
    hint: [
      'Music Player Daemon. Add an output of type "fifo" with format "48000:16:2" to mpd.conf.',
      'Music Player Daemon. Añade a mpd.conf una salida de tipo «fifo» con formato «48000:16:2».',
    ],
    params: [
      {
        key: 'path',
        label: ['Pipe', 'Tubería'],
        kind: 'text',
        default: '/tmp/mpd.fifo',
        required: true,
      },
    ],
  },
  {
    id: 'tcp-listen',
    label: ['TCP, wait for a sender', 'TCP, esperar a un emisor'],
    hint: [
      'Sonium opens a port and another program sends PCM audio to it.',
      'Sonium abre un puerto y otro programa le envía audio PCM.',
    ],
    params: [
      {
        key: 'bind',
        label: ['Address', 'Dirección'],
        kind: 'text',
        default: '0.0.0.0',
        required: true,
      },
      port,
    ],
  },
  {
    id: 'tcp-connect',
    label: ['TCP, connect to a sender', 'TCP, conectar a un emisor'],
    hint: [
      'Sonium connects to a program that serves PCM audio.',
      'Sonium se conecta a un programa que sirve audio PCM.',
    ],
    params: [
      {
        key: 'host',
        label: ['Address', 'Dirección'],
        kind: 'text',
        default: '',
        required: true,
        placeholder: '192.168.1.100',
      },
      port,
    ],
  },
  {
    id: 'ffmpeg-tcp',
    label: ['TCP through ffmpeg', 'TCP mediante ffmpeg'],
    hint: ['ffmpeg waits for a sender of PCM audio.', 'ffmpeg espera a un emisor de audio PCM.'],
    params: [
      {
        key: 'host',
        label: ['Address', 'Dirección'],
        kind: 'text',
        default: '0.0.0.0',
        required: true,
      },
      port,
    ],
  },
  {
    id: 'fifo',
    label: ['Named pipe', 'Tubería con nombre'],
    hint: [
      'Any program that writes PCM audio to a pipe on the server.',
      'Cualquier programa que escriba audio PCM en una tubería del servidor.',
    ],
    params: [
      {
        key: 'path',
        label: ['Pipe', 'Tubería'],
        kind: 'text',
        default: '/tmp/sonium.fifo',
        required: true,
      },
    ],
  },
  {
    id: 'process',
    label: ['Program', 'Programa'],
    hint: [
      'Any program that writes PCM audio to its standard output.',
      'Cualquier programa que escriba audio PCM en su salida estándar.',
    ],
    params: [
      program(''),
      {
        key: 'args',
        label: ['Arguments', 'Argumentos'],
        kind: 'text',
        default: '',
        hint: ['Separated by spaces', 'Separados por espacios'],
      },
    ],
  },
  {
    id: 'stdin',
    label: ['Standard input', 'Entrada estándar'],
    hint: [
      'PCM audio that is piped into the server itself.',
      'Audio PCM que recibe el propio servidor por su entrada estándar.',
    ],
    params: [],
  },
  {
    id: 'meta',
    label: ['Priority', 'Prioridad'],
    hint: [
      'Plays the first of several sources that is active. For example, Spotify takes over from the radio.',
      'Reproduce la primera fuente activa de una lista. Por ejemplo, Spotify sustituye a la radio.',
    ],
    params: [
      { key: 'chain', label: ['Sources', 'Fuentes'], kind: 'text', default: '', required: true },
    ],
  },
]

const FFMPEG = '/usr/bin/ffmpeg'
const PCM = ['-f', 's16le', '-ar', '48000', '-ac', '2', '-']

/** Arguments are separated by `&`, so one that contains it has to be written differently. */
const encode = (arg: string) => arg.replace(/%(?=2[56])/g, '%25').replaceAll('&', '%26')
const decode = (arg: string) => arg.replace(/%2([56])/g, (_, digit) => (digit === '5' ? '%' : '&'))
const pipe = (binary: string, args: string[]) =>
  `pipe://${binary}${args.length ? `?${args.map(encode).join('&')}` : ''}`

/** The address for what somebody entered. Empty while something is missing. */
export function build(type: string, f: Record<string, string>): string {
  const params = TYPES.find((t) => t.id === type)?.params ?? []
  if (params.some((p) => p.required && !f[p.key]?.trim())) return ''
  const v = (key: string) => f[key]?.trim() ?? ''
  const ffmpeg = (...input: string[]) => pipe(FFMPEG, [...input, ...PCM])
  switch (type) {
    case 'stdin':
      return '-'
    case 'fifo':
    case 'mpd':
      return v('path')
    case 'meta':
      return `meta://${v('chain')}`
    case 'tcp-listen':
      return `tcp-listen://${v('bind')}:${v('port')}`
    case 'tcp-connect':
      return `tcp://${v('host')}:${v('port')}`
    case 'ffmpeg-file':
      return ffmpeg(
        ...(f.realtime === 'true' ? ['-re'] : []),
        ...(f.loop === 'true' ? ['-stream_loop', '-1'] : []),
        '-i',
        v('path'),
      )
    case 'ffmpeg-radio':
      return ffmpeg(
        ...(f.reconnect === 'true' ? ['-reconnect', '1', '-reconnect_streamed', '1'] : []),
        ...(f.format !== 'auto' ? ['-f', v('format')] : []),
        '-i',
        v('url'),
      )
    case 'ffmpeg-mac':
      return ffmpeg('-f', 'avfoundation', '-i', `:${v('device')}`)
    case 'ffmpeg-alsa':
      return ffmpeg('-f', 'alsa', '-i', v('device'))
    case 'ffmpeg-pulse':
      return ffmpeg('-f', 'pulse', '-i', v('source'))
    case 'ffmpeg-tcp':
      return ffmpeg(...PCM.slice(0, -1), '-i', `tcp://${v('host')}:${v('port')}?listen`)
    case 'airplay':
      return pipe(v('binary'), ['-o', 'stdout', '--', '-d', '--name', v('name')])
    case 'spotify':
      return pipe(v('binary'), [
        '--backend',
        'pipe',
        '--name',
        v('name'),
        '--bitrate',
        v('bitrate'),
      ])
    case 'process':
      return pipe(v('binary'), v('args').split(/\s+/).filter(Boolean))
    default:
      return ''
  }
}

function guess(uri: string): { type: string; fields: Record<string, string> } | null {
  if (uri === '-') return { type: 'stdin', fields: {} }
  const [, scheme, rest = ''] = /^([\w-]+):\/\/(.*)$/.exec(uri) ?? []
  const [, host = '', portOf = ''] = /^(.*):(\d+)$/.exec(rest) ?? []
  if (!scheme) return { type: /\bmpd\b/.test(uri) ? 'mpd' : 'fifo', fields: { path: uri } }
  if (scheme === 'meta') return { type: 'meta', fields: { chain: rest } }
  if (scheme === 'tcp-listen') return { type: 'tcp-listen', fields: { bind: host, port: portOf } }
  if (scheme === 'tcp') return { type: 'tcp-connect', fields: { host, port: portOf } }
  if (scheme !== 'pipe') return null

  const cut = rest.indexOf('?')
  const binary = cut < 0 ? rest : rest.slice(0, cut)
  const args =
    cut < 0
      ? []
      : rest
          .slice(cut + 1)
          .split('&')
          .map(decode)
  const after = (flag: string) => args[args.indexOf(flag) + 1] ?? ''
  if (binary === FFMPEG) {
    const input = after('-i')
    const format = after('-f')
    const tcp = /^tcp:\/\/(.*):(\d+)\?listen$/.exec(input)
    if (tcp) return { type: 'ffmpeg-tcp', fields: { host: tcp[1]!, port: tcp[2]! } }
    if (format === 'avfoundation')
      return { type: 'ffmpeg-mac', fields: { device: input.replace(/^:/, '') } }
    if (format === 'alsa') return { type: 'ffmpeg-alsa', fields: { device: input } }
    if (format === 'pulse') return { type: 'ffmpeg-pulse', fields: { source: input } }
    if (/^https?:/.test(input)) {
      const fields = {
        url: input,
        format: format === 's16le' ? 'auto' : format,
        reconnect: String(args.includes('-reconnect')),
      }
      return { type: 'ffmpeg-radio', fields }
    }
    const fields = {
      path: input,
      loop: String(args.includes('-stream_loop')),
      realtime: String(args.includes('-re')),
    }
    return { type: 'ffmpeg-file', fields }
  }
  if (binary.endsWith('shairport-sync'))
    return { type: 'airplay', fields: { binary, name: after('--name') } }
  if (binary.endsWith('librespot')) {
    const fields = { binary, name: after('--name'), bitrate: after('--bitrate') }
    return { type: 'spotify', fields }
  }
  return binary.includes('ffmpeg')
    ? null
    : { type: 'process', fields: { binary, args: args.join(' ') } }
}

/** The form for an address, or nothing if the form would change what it does. */
export function parse(uri: string) {
  const found = guess(uri)
  return found && build(found.type, found.fields) === uri ? found : null
}
