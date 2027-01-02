<script lang="ts">
  import { api, type DependencyActionResult, type SystemInfo } from '../lib/api'
  import { span } from '../lib/format'
  import { t } from '../lib/i18n.svelte'
  import { live } from '../lib/live.svelte'
  import { attempt } from '../lib/toast.svelte'
  import { ask } from '../ui/ask.svelte'

  let info = $state.raw<SystemInfo | null>(null)
  let busy = $state('')
  let result = $state.raw<DependencyActionResult | null>(null)
  const load = async () => (info = await api.systemInfo())
  attempt(load)

  async function run(id: string, action: 'install' | 'update' | 'remove') {
    busy = id + action
    result = null
    await attempt(async () => {
      result = await api.dependencyAction(id, action)
      await load()
    })
    busy = ''
  }
  async function restart() {
    if (await ask(t('restart.ask'), t('restart')))
      await attempt(() => api.restartServer(), t('restart.asked'))
  }
</script>

<section class="panel flex flex-wrap items-center gap-x-10 gap-y-4 p-4">
  <dl class="flex grow flex-wrap gap-x-10 gap-y-3">
    {#each [[t('system.version'), live.version], [t('system.uptime'), span(live.data.uptime)], [t('system.platform'), info && `${info.os} ${info.arch}`], [t('system.audio'), info?.audio_stack.join(', ')], [t('system.packages'), info && (info.package_manager ?? t('system.manual'))]] as [label, value] (label)}
      <div>
        <dt class="hint">{label}</dt>
        <dd class="num font-medium">{value || '–'}</dd>
      </div>
    {/each}
  </dl>
  <button class="btn" onclick={restart}>{t('restart.server')}</button>
</section>

{#if info}
  <section class="grid gap-3">
    <div>
      <h2>{t('system.tools')}</h2>
      <p class="hint mt-1">{t('system.tools_hint')}</p>
    </div>
    <div class="panel divide-y divide-line">
      {#each info.dependencies as dep (dep.id)}
        {const actions = $derived(
          dep.installed
            ? ([
                ['update', dep.update_hint],
                ['remove', dep.remove_hint],
              ] as const)
            : ([['install', dep.install_hint]] as const),
        )}
        <div class="flex flex-wrap items-center gap-x-4 gap-y-2 p-4">
          <div class="min-w-48 grow">
            <p class="font-medium">
              {dep.label}
              <span class="tag ml-1 {dep.installed ? 'text-good!' : ''}">
                {t(dep.installed ? 'system.installed' : 'system.missing')}
              </span>
            </p>
            <p class="hint">{dep.purpose}</p>
            {#if dep.version}<p class="num hint">{dep.version}</p>{/if}
          </div>
          {#each actions as [action, command] (action)}
            <button
              class="btn"
              disabled={!!busy || !command}
              title={command ?? t('system.by_hand')}
              onclick={() => run(dep.id, action)}
            >
              {t(busy === dep.id + action ? 'busy' : `system.${action}`)}
            </button>
          {/each}
        </div>
      {/each}
    </div>
  </section>
{/if}
{#if result}
  <section class="panel grid gap-2 p-4" role="status">
    <p class="font-medium {result.success ? 'text-good' : 'text-bad'}">
      {t(result.success ? 'system.done' : 'system.failed')}
    </p>
    <pre class="max-h-80 overflow-auto rounded-lg bg-raised p-3 text-xs whitespace-pre-wrap">{[
        `$ ${result.command}`,
        result.stdout,
        result.stderr,
      ]
        .filter(Boolean)
        .join('\n')}</pre>
  </section>
{/if}
