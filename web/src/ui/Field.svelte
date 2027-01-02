<script lang="ts">
  import type { Snippet } from 'svelte'

  let {
    label,
    hint,
    children,
    class: extra = '',
  }: { label: string; hint?: string; children: Snippet; class?: string } = $props()
</script>

<label class="grid content-start gap-1 {extra}">
  <span class="label">{label}</span>
  {@render children()}
  {#if hint}<span class="hint">{hint}</span>{/if}
</label>
