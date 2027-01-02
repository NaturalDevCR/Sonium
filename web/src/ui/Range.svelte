<script lang="ts">
  import type { HTMLInputAttributes } from 'svelte/elements'

  /** A slider whose track is filled up to the value. */
  let {
    value = $bindable(),
    min = 0,
    max = 1,
    ...rest
  }: Omit<HTMLInputAttributes, 'value' | 'min' | 'max' | 'type'> & {
    value: number
    min?: number
    max?: number
  } = $props()
</script>

<input
  type="range"
  {min}
  {max}
  bind:value
  {...rest}
  style:--fill="{((value - min) / (max - min)) * 100}%"
/>
