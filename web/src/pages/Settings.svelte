<script lang="ts">
  import { t } from '../lib/i18n.svelte'
  import { route } from '../lib/route.svelte'
  import Restart from '../ui/Restart.svelte'
  import Backups from './Backups.svelte'
  import Config from './Config.svelte'
  import Diagnostics from './Diagnostics.svelte'
  import Logs from './Logs.svelte'
  import System from './System.svelte'
  import Tuning from './Tuning.svelte'
  import Users from './Users.svelte'

  const PAGES = [
    ['', 'settings.system', System],
    ['diagnostics', 'settings.diagnostics', Diagnostics],
    ['backups', 'settings.backups', Backups],
    ['latency', 'settings.latency', Tuning],
    ['users', 'settings.users', Users],
    ['config', 'settings.config', Config],
    ['logs', 'settings.logs', Logs],
  ] as const
  const here = $derived(route.match('/settings/:page')?.[0] ?? '')
  const Page = $derived(PAGES.find(([path]) => path === here)?.[2])
</script>

<div class="grid gap-3">
  <h1>{t('nav.settings')}</h1>
  <nav class="tabs" aria-label={t('nav.settings')}>
    {#each PAGES as [path, label] (path)}
      <a
        href="/settings{path && '/' + path}"
        aria-current={path === here ? 'page' : undefined}
        {@attach (node) => {
          if (path === here) node.scrollIntoView({ block: 'nearest', inline: 'center' })
        }}
      >
        {t(label)}
      </a>
    {/each}
  </nav>
</div>
<Restart />
{#if Page}<Page />{:else}<p>{t('not_found')}</p>{/if}
