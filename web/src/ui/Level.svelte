<script lang="ts">
  import { live } from '../lib/live.svelte'

  /** How loud a source is at the moment. */
  let { stream }: { stream: string } = $props()
  const db = $derived(live.data.levels[stream] ?? -90)
</script>

<div class="h-1 overflow-hidden rounded-full bg-line" aria-hidden="true">
  <div
    class="h-full origin-left rounded-full bg-good transition-transform duration-100 ease-linear"
    style:transform="scaleX({Math.min(1, Math.max(0, (db + 60) / 60))})"
  ></div>
</div>
