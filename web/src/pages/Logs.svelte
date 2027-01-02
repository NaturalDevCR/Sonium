<script lang="ts">
  import { tick } from 'svelte'
  import { api, type SystemLogOptions } from '../lib/api'
  import { t } from '../lib/i18n.svelte'
  import { errorText } from '../lib/toast.svelte'

  const TIMES = ['1h', '2h', '6h', '12h', '24h', 'all'] as const
  let since = $state<NonNullable<SystemLogOptions['since']>>('2h')
  let lines = $state.raw<string[] | null>(null)
  let problem = $state('')
  let box = $state<HTMLElement>()

  async function load(time: typeof since) {
    try {
      const text = await api.systemLogs({ since: time, lines: 800 })
      if (time !== since) return
      const end = !box || box.scrollHeight - box.scrollTop <= box.clientHeight + 40
      lines = text.split('\n').filter((line) => line.trim())
      problem = ''
      await tick()
      if (end) box?.scrollTo(0, box.scrollHeight)
    } catch (e) {
      problem = errorText(e)
    }
  }
  $effect(() => {
    const time = since
    load(time)
    const timer = setInterval(() => !document.hidden && load(time), 4000)
    return () => clearInterval(timer)
  })
  const color = (line: string) =>
    /\bERROR\b/.test(line) ? 'text-bad' : /\bWARN\b/.test(line) ? 'text-warn' : ''
</script>

<div class="segments justify-self-start" role="group" aria-label={t('logs.since')}>
  {#each TIMES as time (time)}
    <button aria-pressed={since === time} onclick={() => (since = time)}>
      {time === 'all' ? t('all') : time.replace('h', ' h')}
    </button>
  {/each}
</div>
{#if problem}<p class="text-bad" role="alert">{problem}</p>{/if}
<div
  bind:this={box}
  class="panel h-[65dvh] overflow-auto p-3 font-mono text-xs leading-relaxed"
  tabindex="-1"
>
  {#each lines ?? [] as line, i (i)}
    <p class="break-words whitespace-pre-wrap {color(line)}">{line}</p>
  {:else}
    {#if lines}<p class="text-soft">{t('logs.empty')}</p>{/if}
  {/each}
</div>
