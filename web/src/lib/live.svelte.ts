import { api, type Event, type Meters, type Spectrum } from './api'
import { apply, empty, load } from './model'

/** The server sends a sign of life every five seconds. */
const SILENCE_MS = 12_000
/** Levels arrive twelve times a second. Without any for this long nothing plays. */
const STALE_MS = 600

/** The state of the server, kept up to date by its events. */
class Live {
  data = $state(empty())
  connected = $state(false)
  /** The first state has arrived. */
  ready = $state(false)
  version = $state('')
  meters = $state.raw<Meters | null>(null)
  spectrum = $state.raw<Spectrum | null>(null)

  #wanted = false
  #socket: WebSocket | null = null
  #retry: ReturnType<typeof setTimeout> | undefined
  #silence: ReturnType<typeof setTimeout> | undefined
  #stale: ReturnType<typeof setTimeout> | undefined
  #attempts = 0
  #watched: string | null = null

  start() {
    if (this.#wanted) return
    this.#wanted = true
    void this.#connect()
  }

  stop() {
    this.#wanted = false
    clearTimeout(this.#retry)
    this.#drop()
    this.ready = false
    this.data = empty()
  }

  /** Asks for the levels of one speaker. Only then it measures them. */
  watch(client: string | null) {
    this.#watched = client
    this.#clear()
    this.#ask()
  }

  async reload() {
    const [clients, groups, streams] = await Promise.all([
      api.clients(),
      api.groups(),
      api.streams(),
    ])
    load(this.data, clients, groups, streams)
    this.ready = true
  }

  async #connect() {
    try {
      const { ticket } = await api.ticket()
      if (!this.#wanted) return
      const scheme = location.protocol === 'https:' ? 'wss' : 'ws'
      const socket = new WebSocket(`${scheme}://${location.host}/api/events`, ticket)
      this.#socket = socket
      // What happens while the state is loading would get lost.
      let waiting: Event[] | null = []
      socket.onmessage = ({ data }) => {
        this.#heard()
        const event = JSON.parse(data) as Event
        if (waiting) waiting.push(event)
        else this.#take(event)
      }
      socket.onclose = () => this.#lost(socket)
      socket.onopen = async () => {
        this.#heard()
        try {
          const [status] = await Promise.all([api.status(), this.reload()])
          this.version = status.version
          this.data.uptime = status.uptime_s
        } catch {
          socket.close()
          return
        }
        if (this.#socket !== socket) return
        const missed = waiting!
        waiting = null
        missed.forEach((event) => this.#take(event))
        this.connected = true
        this.#attempts = 0
        this.#ask()
      }
    } catch {
      this.#again()
    }
  }

  #take(event: Event) {
    if (event.type !== 'dsp_meters') return apply(this.data, event)
    if (event.client_id !== this.#watched) return
    this.meters = event.meters
    this.spectrum = event.spectrum
    clearTimeout(this.#stale)
    this.#stale = setTimeout(() => this.#clear(), STALE_MS)
  }

  #clear() {
    clearTimeout(this.#stale)
    this.meters = null
    this.spectrum = null
  }

  #ask() {
    if (this.#socket?.readyState === WebSocket.OPEN)
      this.#socket.send(JSON.stringify({ type: 'watch_dsp', client_id: this.#watched }))
  }

  #heard() {
    clearTimeout(this.#silence)
    this.#silence = setTimeout(() => this.#drop(), SILENCE_MS)
  }

  /** A dead connection may take minutes to close, so nobody waits for it. */
  #drop() {
    const socket = this.#socket
    if (!socket) return
    socket.close()
    this.#lost(socket)
  }

  #lost(socket: WebSocket) {
    if (this.#socket !== socket) return
    this.#socket = null
    clearTimeout(this.#silence)
    this.connected = false
    this.#clear()
    this.#again()
  }

  #again() {
    if (!this.#wanted) return
    clearTimeout(this.#retry)
    const delay = Math.min(1000 * 1.5 ** this.#attempts++, 15_000)
    this.#retry = setTimeout(() => void this.#connect(), delay)
  }
}

export const live = new Live()
