<script lang="ts">
  import {
    Activity,
    Grid3x3,
    LayoutGrid,
    LogOut,
    Menu,
    Moon,
    Radio,
    Settings2,
    Speaker,
    Sun,
    SunMoon,
    TriangleAlert,
  } from '@lucide/svelte'
  import { clientName } from '../lib/format'
  import { t } from '../lib/i18n.svelte'
  import { live } from '../lib/live.svelte'
  import { online } from '../lib/model'
  import { route } from '../lib/route.svelte'
  import { session } from '../lib/session.svelte'
  import { theme } from '../lib/theme.svelte'
  import Language from '../ui/Language.svelte'
  import Logo from '../ui/Logo.svelte'
  import Matrix from './Matrix.svelte'
  import Settings from './Settings.svelte'
  import Sound from './Sound.svelte'
  import Sources from './Sources.svelte'
  import Speakers from './Speakers.svelte'
  import Sync from './Sync.svelte'
  import Zones from './Zones.svelte'

  let menu = $state(false)
  const speaker = $derived(route.match('/speakers/:id')?.[0])
  const speakers = $derived(
    live.data.clients.toSorted(
      (a, b) => Number(online(b)) - Number(online(a)) || clientName(a).localeCompare(clientName(b)),
    ),
  )
  const title = $derived.by(() => {
    const client = speakers.find((c) => c.id === speaker)
    if (client) return clientName(client)
    const page = (['matrix', 'sync', 'sources', 'speakers', 'settings'] as const).find((name) =>
      route.path.startsWith(`/${name}`),
    )
    return t(page ? `nav.${page}` : 'nav.zones')
  })
  $effect(() => {
    document.title = `${title} · Sonium`
  })
  $effect(() => {
    void route.path
    menu = false
  })

  const themes = { auto: SunMoon, light: Sun, dark: Moon }
  const ThemeIcon = $derived(themes[theme.choice])
</script>

{#snippet link(href: string, label: string, Icon: typeof Menu)}
  {const here = $derived(
    route.path === href || (href !== '/' && route.path.startsWith(href + '/')),
  )}
  <a
    {href}
    aria-current={route.path === href ? 'page' : undefined}
    class="flex min-h-9 items-center gap-3 rounded-lg px-2.5 text-sm font-medium max-lg:min-h-11 {here
      ? 'bg-ink/8 text-ink'
      : 'text-soft hover:bg-ink/5 hover:text-ink'}"
  >
    <Icon size={18} aria-hidden="true" />
    {label}
  </a>
{/snippet}

<div class="lg:grid lg:min-h-dvh lg:grid-cols-[16.5rem_minmax(0,1fr)]">
  <header
    class="sticky top-0 z-20 flex items-center gap-1 border-b border-line bg-bg/85 px-2 py-1 backdrop-blur-md lg:hidden"
  >
    <button
      class="icon-btn"
      aria-label={t('menu')}
      aria-expanded={menu}
      onclick={() => (menu = !menu)}
    >
      <Menu />
    </button>
    <span class="truncate text-base font-semibold tracking-tight">{title}</span>
  </header>

  {#if menu}
    <button
      class="fixed inset-0 z-20 bg-[var(--shade)] lg:hidden"
      aria-label={t('close')}
      onclick={() => (menu = false)}
    ></button>
  {/if}
  <nav
    aria-label={t('menu')}
    class="z-30 flex w-[16.5rem] flex-col gap-0.5 overflow-y-auto border-r border-line bg-bg p-3 max-lg:fixed max-lg:inset-y-0 max-lg:left-0 lg:sticky lg:top-0 lg:h-dvh {menu
      ? ''
      : 'max-lg:hidden'}"
  >
    <a href="/" class="mb-4 flex items-center gap-2 px-1 pt-2">
      <Logo />
      <span class="text-lg font-semibold tracking-tight">Sonium</span>
    </a>
    {@render link('/', t('nav.zones'), LayoutGrid)}
    {#if session.can('operator')}
      {@render link('/matrix', t('nav.matrix'), Grid3x3)}
      {@render link('/sources', t('nav.sources'), Radio)}
      {@render link('/sync', t('nav.sync'), Activity)}
    {/if}
    {#if session.can('admin')}{@render link('/settings', t('nav.settings'), Settings2)}{/if}

    <div class="mt-4 grid gap-0.5">
      {@render link('/speakers', t('nav.speakers'), Speaker)}
      {#each speakers as c (c.id)}
        {const here = $derived(c.id === speaker)}
        <a
          href="/speakers/{encodeURIComponent(c.id)}"
          aria-current={here ? 'page' : undefined}
          class="ml-4.5 flex min-h-8 items-center gap-2.5 rounded-lg px-2.5 text-sm max-lg:min-h-11 {here
            ? 'bg-ink/8'
            : 'text-soft hover:bg-ink/5 hover:text-ink'}"
        >
          <span class="size-1.5 shrink-0 rounded-full {online(c) ? 'bg-good' : 'bg-soft/50'}"
          ></span>
          <span class="min-w-0 grow truncate">{clientName(c)}</span>
          {#if !online(c)}<span class="sr-only">{t('offline')}</span>{/if}
          {#if c.dsp.enabled}<span class="text-xs font-medium text-accent">DSP</span>{/if}
        </a>
      {/each}
    </div>

    <div class="mt-auto pt-4"><Language class="w-full" /></div>
    <div class="mt-2 flex items-center gap-0.5 border-t border-line pt-3">
      <span
        class="mr-1 grid size-7 shrink-0 place-items-center rounded-full bg-ink/10 text-xs font-semibold uppercase"
        aria-hidden="true"
      >
        {session.user?.username.slice(0, 1)}
      </span>
      <span class="grow truncate text-sm">{session.user?.username}</span>
      <button
        class="icon-btn"
        onclick={() =>
          theme.set(({ auto: 'light', light: 'dark', dark: 'auto' } as const)[theme.choice])}
        aria-label="{t('theme')}: {t(`theme.${theme.choice}`)}"
        title="{t('theme')}: {t(`theme.${theme.choice}`)}"
      >
        <ThemeIcon size={17} />
      </button>
      <button
        class="icon-btn"
        onclick={() => session.logout()}
        aria-label={t('logout')}
        title={t('logout')}
      >
        <LogOut size={17} />
      </button>
    </div>
    {#if live.version}<p class="num px-2 pt-1 text-xs text-soft">Sonium {live.version}</p>{/if}
  </nav>

  <main
    class="mx-auto grid w-full max-w-[84rem] content-start gap-6 px-4 pt-5 pb-20 sm:px-6 lg:px-8"
  >
    {#if live.ready && !live.connected}
      <p class="flex items-center gap-2 rounded-lg bg-warn-soft px-4 py-2 text-sm" role="status">
        <TriangleAlert size={18} />{t('reconnecting')}
      </p>
    {/if}
    {#if !live.ready}
      <p class="py-20 text-center text-soft" role="status">{t('connecting')}</p>
    {:else if route.path === '/'}
      <Zones />
    {:else if route.path === '/speakers'}
      <Speakers />
    {:else if speaker !== undefined}
      {#key speaker}<Sound id={speaker} />{/key}
    {:else if route.path === '/matrix' && session.can('operator')}
      <Matrix />
    {:else if route.path === '/sources' && session.can('operator')}
      <Sources />
    {:else if route.path === '/sync' && session.can('operator')}
      <Sync />
    {:else if route.match('/settings') || route.match('/settings/:page')}
      {#if session.can('admin')}<Settings />{:else}<h1>{t('not_found')}</h1>{/if}
    {:else}
      <h1>{t('not_found')}</h1>
      <a class="text-accent underline" href="/">{t('nav.zones')}</a>
    {/if}
  </main>
</div>
