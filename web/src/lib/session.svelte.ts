import { api, setToken, setUnauthorizedHandler, type Role, type UserView } from './api'

const RANK: Record<Role, number> = { viewer: 0, operator: 1, admin: 2 }
const STORE = 'auth'

/** Who is using the interface. */
class Session {
  user = $state.raw<UserView | null>(null)

  constructor() {
    try {
      const saved = JSON.parse(localStorage.getItem(STORE) ?? '{}')
      if (saved.token && saved.user) this.#take(saved.token, saved.user)
    } catch {
      // Somebody changed it. Signing in again helps.
    }
    setUnauthorizedHandler(() => this.#forget())
  }

  can(role: Role): boolean {
    return !!this.user && RANK[this.user.role] >= RANK[role]
  }

  async login(name: string, password: string) {
    const { token, user } = await api.login(name, password)
    this.#take(token, user)
  }

  /** The rights may have changed since the last visit. */
  async refresh() {
    const user = await api.me()
    const { token } = JSON.parse(localStorage.getItem(STORE) ?? '{}')
    if (this.user && token) this.#take(token, user)
  }

  async logout() {
    await api.logout().catch(() => {})
    this.#forget()
  }

  #take(token: string, user: UserView) {
    setToken(token)
    this.user = user
    localStorage.setItem(STORE, JSON.stringify({ token, user }))
  }

  #forget() {
    setToken(null)
    this.user = null
    localStorage.removeItem(STORE)
  }
}

export const session = new Session()
