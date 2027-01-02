import { ApiError } from './api'
import { t } from './i18n.svelte'

type Toast = { id: number; text: string; bad: boolean; times: number }

class Toasts {
  list = $state<Toast[]>([])
  /** Grows with every message, because a repeated one has to come to the front again. */
  raised = $state(0)
  #next = 1
  #timers = new Map<number, ReturnType<typeof setTimeout>>()

  /** A message that is still in sight is counted and stays longer, instead of covering more. */
  show(text: string, bad = false) {
    const same = this.list.find((t) => t.text === text && t.bad === bad)
    const id = same?.id ?? this.#next++
    if (same) same.times++
    else this.list.push({ id, text, bad, times: 1 })
    this.raised++
    clearTimeout(this.#timers.get(id))
    this.#timers.set(
      id,
      setTimeout(() => this.close(id), bad ? 8000 : 3500),
    )
  }

  close(id: number) {
    clearTimeout(this.#timers.get(id))
    this.#timers.delete(id)
    this.list = this.list.filter((t) => t.id !== id)
  }
}

export const toasts = new Toasts()

/** The server explains its refusals in English. */
export function errorText(e: unknown): string {
  if (!(e instanceof ApiError)) return t('error.unknown')
  if (e.status === 0) return t('error.offline')
  if (e.status === 403) return t('error.forbidden')
  return e.message.charAt(0).toUpperCase() + e.message.slice(1)
}

/** Runs something, reports problems, and tells whether it worked. */
export async function attempt(work: () => Promise<unknown>, done?: string): Promise<boolean> {
  try {
    await work()
    if (done) toasts.show(done)
    return true
  } catch (e) {
    if (!(e instanceof ApiError)) console.error(e)
    toasts.show(errorText(e), true)
    return false
  }
}
