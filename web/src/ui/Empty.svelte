<script lang="ts">
  import type { Snippet } from 'svelte'
  let { text, children }: { text: string; children?: Snippet } = $props()
</script>

<div class="grid justify-items-center gap-3 px-4 py-10 text-center text-soft">
  <p class="max-w-prose">{text}</p>
  {@render children?.()}
</div>
