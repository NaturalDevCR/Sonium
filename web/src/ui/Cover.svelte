<script lang="ts">
  import { hue } from '../lib/tint'

  /** Artwork, or a picture of its own for every artist if there is none. */
  let {
    src,
    seed = '',
    size = 'size-11',
    round = 'rounded-md',
  }: { src?: string | null; seed?: string; size?: string; round?: string } = $props()
  let broken = $state<string | null>(null)
  const h = $derived(hue(seed))
  const turn = $derived((h * 7) % 360)
  const PLACES = [
    [24, 76],
    [76, 76],
    [24, 24],
    [76, 24],
    [50, 84],
    [14, 50],
  ] as const
  const place = $derived(PLACES[h % PLACES.length]!)
</script>

{#if src && broken !== src}
  <img
    {src}
    alt=""
    loading="lazy"
    class="{size} {round} shrink-0 bg-raised object-cover"
    onerror={() => (broken = src)}
  />
{:else}
  <span
    aria-hidden="true"
    class="{size} {round} block shrink-0 overflow-hidden"
    style:background="linear-gradient({turn}deg, oklch(0.72 0.17 {h}), oklch(0.45 0.16 {(h + 55) %
      360}))"
  >
    {#if seed}
      <svg viewBox="0 0 100 100" class="size-full">
        <g fill="none" stroke="#fff">
          {#each [26, 40, 54, 68, 82] as r, i (r)}
            <circle cx={place[0]} cy={place[1]} {r} stroke-width="7" opacity={0.26 - i * 0.045} />
          {/each}
        </g>
        <circle cx={place[0]} cy={place[1]} r="13" fill="#fff" opacity=".85" />
      </svg>
    {/if}
  </span>
{/if}
