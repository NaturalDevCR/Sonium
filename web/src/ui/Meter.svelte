<script lang="ts">
  let {
    label,
    value,
    min,
    max,
    unit = 'dB',
    from = min,
    hot,
    mark,
  }: {
    label: string
    value: number | undefined
    min: number
    max: number
    unit?: string
    /** Where the bar begins, for values that go both ways. */
    from?: number
    /** From here on the bar warns. */
    hot?: number
    /** A line across the bar, such as a threshold. */
    mark?: number
  } = $props()

  const at = (v: number) => ((Math.min(max, Math.max(min, v)) - min) / (max - min)) * 100
  const a = $derived(at(from))
  const b = $derived(at(value ?? from))
</script>

<div class="grid gap-1">
  <div class="flex justify-between gap-2 text-sm">
    <span class="text-soft">{label}</span>
    <span class="num font-medium">
      {value === undefined
        ? '–'
        : value <= min && from === min
          ? `< ${min}`
          : (Math.abs(value) < 0.05 ? 0 : value).toFixed(1)}
      {unit}
    </span>
  </div>
  <div class="relative h-2 overflow-hidden rounded-full bg-line">
    <div
      class="absolute inset-y-0 rounded-full {hot !== undefined && (value ?? min) > hot
        ? 'bg-bad'
        : 'bg-accent'}"
      style:left="{Math.min(a, b)}%"
      style:width="{Math.abs(b - a)}%"
    ></div>
    {#if mark !== undefined}
      <div class="absolute inset-y-0 w-0.5 -translate-x-1/2 bg-ink" style:left="{at(mark)}%"></div>
    {/if}
  </div>
</div>
