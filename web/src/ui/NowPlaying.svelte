<script lang="ts">
  import type { Stream } from '../lib/api'
  import { clock, streamName } from '../lib/format'
  import Cover from './Cover.svelte'

  /** What a source plays, as far as it tells. */
  let { stream }: { stream: Stream } = $props()
  const m = $derived(stream.metadata)
  const details = $derived([m?.artist, m?.album].filter(Boolean).join(' · '))
  const title = $derived(m?.title || details || streamName(stream))

  let now = $state(Date.now())
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 1000)
    return () => clearInterval(timer)
  })
  /** The published position only advances while the source plays. */
  const position = $derived.by(() => {
    if (m?.position_ms == null) return null
    const since =
      stream.status === 'playing' && m.position_updated_at
        ? Math.max(0, now - Date.parse(m.position_updated_at))
        : 0
    return Math.min(m.position_ms + since, m.duration_ms ?? Infinity)
  })
</script>

<div class="flex min-w-0 items-center gap-3">
  <Cover src={m?.artwork_url} seed={m?.artist || title} size="size-14" round="rounded-lg" />
  <div class="min-w-0 grow">
    <p class="truncate font-medium">{title}</p>
    <p class="truncate text-sm text-soft">
      {m?.title ? details || streamName(stream) : stream.codec.toUpperCase()}
    </p>
    {#if position !== null}
      <div class="num mt-1 flex items-center gap-2 text-xs text-soft">
        {clock(position)}
        {#if m?.duration_ms}
          <span class="h-1 grow overflow-hidden rounded-full bg-line">
            <span class="block h-full bg-accent" style:width="{(position / m.duration_ms) * 100}%"
            ></span>
          </span>
          {clock(m.duration_ms)}
        {/if}
      </div>
    {/if}
  </div>
</div>
