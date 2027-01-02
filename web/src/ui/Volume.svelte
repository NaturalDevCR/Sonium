<script lang="ts">
  import { Volume1, Volume2, VolumeX } from '@lucide/svelte'
  import { onDestroy } from 'svelte'
  import { t } from '../lib/i18n.svelte'
  import Range from './Range.svelte'

  /** Shows at once what somebody chooses, and tells the server not more often than it needs. */
  let {
    label,
    volume,
    muted,
    disabled = false,
    onset,
  }: {
    label: string
    volume: number
    muted: boolean
    disabled?: boolean
    onset: (volume: number, muted: boolean) => unknown
  } = $props()

  let chosen = $state<{ volume: number; muted: boolean } | null>(null)
  const shown = $derived(chosen ?? { volume: Math.round(volume), muted })
  const Icon = $derived(
    shown.muted || !shown.volume ? VolumeX : shown.volume < 50 ? Volume1 : Volume2,
  )

  let timer: ReturnType<typeof setTimeout> | undefined
  let release: ReturnType<typeof setTimeout> | undefined
  function choose(next: { volume: number; muted: boolean }) {
    chosen = next
    clearTimeout(release)
    timer ??= setTimeout(async () => {
      timer = undefined
      const sent = chosen!
      await onset(sent.volume, sent.muted)
      // The answer of the server arrives a moment later, as an event.
      if (chosen === sent) release = setTimeout(() => (chosen = null), 400)
    }, 100)
  }
  onDestroy(() => clearTimeout(release))
</script>

<div class="flex items-center gap-1.5">
  <button
    class="icon-btn"
    {disabled}
    aria-pressed={shown.muted}
    aria-label="{t('mute')}: {label}"
    onclick={() => choose({ ...shown, muted: !shown.muted })}
  >
    <Icon size={18} class={shown.muted ? 'text-bad' : ''} />
  </button>
  <Range
    max={100}
    step={1}
    {disabled}
    class="min-w-0 {shown.muted ? 'opacity-50' : ''}"
    aria-label="{t('volume')}: {label}"
    bind:value={() => shown.volume, (volume) => choose({ volume, muted: shown.muted })}
  />
  <span class="num w-8 shrink-0 text-right text-sm text-soft">{shown.volume}</span>
</div>
