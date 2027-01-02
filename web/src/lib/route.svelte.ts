/** Where pages were before, for bookmarks. */
const MOVED: Record<string, string> = {
  '/login': '/',
  '/change-password': '/',
  '/admin': '/',
  '/admin/dashboard': '/',
  '/admin/groups': '/',
  '/admin/streams': '/sources',
  '/admin/clients': '/speakers',
  '/admin/health': '/sync',
  '/admin/system': '/settings',
  '/admin/config': '/settings/config',
  '/admin/users': '/settings/users',
}

class Route {
  path = $state(location.pathname)

  constructor() {
    this.read()
  }

  go(href: string, replace = false) {
    history[replace ? 'replaceState' : 'pushState'](null, '', href)
    this.read()
    scrollTo(0, 0)
  }

  read() {
    const moved = MOVED[location.pathname.replace(/(.)\/$/, '$1')]
    if (moved) history.replaceState(null, '', moved)
    this.path = location.pathname
  }

  /** The parts of the address if it fits, for example `match('/speakers/:id')`. */
  match(pattern: string): string[] | null {
    const want = pattern.split('/')
    const have = this.path.replace(/\/$/, '').split('/')
    if (want.length !== have.length) return null
    const found: string[] = []
    for (const [i, part] of want.entries()) {
      if (part.startsWith(':')) found.push(decodeURIComponent(have[i]!))
      else if (part !== have[i]) return null
    }
    return found
  }
}

export const route = new Route()

addEventListener('popstate', () => route.read())

/** Turns ordinary links into navigation without loading the page again. */
document.addEventListener('click', (e) => {
  const link = (e.target as Element).closest?.('a')
  const plain = e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey
  const href = link?.getAttribute('href')
  if (!link || !plain || e.defaultPrevented || link.target || link.hasAttribute('download')) return
  if (!href?.startsWith('/')) return
  e.preventDefault()
  route.go(href)
})
