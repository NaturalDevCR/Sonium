<script lang="ts">
  import { api } from '../lib/api'
  import { t } from '../lib/i18n.svelte'
  import { restart } from '../lib/restart.svelte'
  import { attempt } from '../lib/toast.svelte'
  import { ask } from './ask.svelte'

  async function now() {
    if (!(await ask(t('restart.ask'), t('restart')))) return
    if (await attempt(() => api.restartServer(), t('restart.asked'))) restart.needed = false
  }
</script>

{#if restart.needed}
  <div
    class="flex flex-wrap items-center justify-between gap-3 rounded-lg bg-warn-soft py-2 pr-2 pl-4 text-sm"
    role="status"
  >
    {t('restart.needed')}
    <button class="btn" onclick={now}>{t('restart')}</button>
  </div>
{/if}
