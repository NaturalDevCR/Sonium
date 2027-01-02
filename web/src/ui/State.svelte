<script lang="ts">
  import type { Stream } from '../lib/api'
  import { t } from '../lib/i18n.svelte'

  /** Whether a source plays. */
  let { stream }: { stream: Stream } = $props()
  const COLORS = {
    playing: 'bg-good',
    idle: 'bg-soft/60',
    recovering: 'bg-warn',
    error: 'bg-bad',
  } as const
</script>

<span class="flex shrink-0 items-center gap-1.5 text-sm text-soft">
  <span class="size-2 rounded-full {COLORS[stream.status]}"></span>
  {t(`stream.${stream.status}`)}
  {#if stream.status === 'recovering' && stream.recovery}
    <span class="num">({stream.recovery.attempt})</span>
  {/if}
</span>
