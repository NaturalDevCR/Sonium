<script lang="ts">
  /** The bars of the logo, without the name below. */
  let { class: extra = 'size-8' }: { class?: string } = $props()
  const BARS = [
    [0, 113, 275],
    [0, 412, 549],
    [1, 40, 328],
    [1, 421, 588],
    [2, 2, 198],
    [2, 240, 382],
    [2, 425, 625],
    [3, 40, 205],
    [3, 294, 586],
    [4, 84, 212],
    [4, 350, 515],
  ] as const
</script>

<svg viewBox="-112 0 560 628" class={extra} aria-hidden="true">
  <defs>
    <linearGradient id="logo" x1="0" y1="0" x2="0" y2="628" gradientUnits="userSpaceOnUse">
      <stop offset="0" stop-color="#8b46ff" />
      <stop offset="1" stop-color="#5a5cff" />
    </linearGradient>
  </defs>
  {#each BARS as [column, top, bottom] (top * 10 + column)}
    <rect x={column * 72.5} y={top} width="46" height={bottom - top} rx="23" fill="url(#logo)" />
  {/each}
</svg>
