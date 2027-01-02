<script lang="ts">
  import Range from './Range.svelte'

  /** A range with its value, optionally with a logarithmic scale. */
  let {
    label,
    value = $bindable(),
    min,
    max,
    step = 0.1,
    unit = '',
    log = false,
    disabled = false,
    onchange,
  }: {
    label: string
    value: number
    min: number
    max: number
    step?: number
    unit?: string
    log?: boolean
    disabled?: boolean
    onchange?: () => void
  } = $props()

  const digits = $derived(Math.max(0, -Math.floor(Math.log10(step))))
  const round = (v: number) => Number((Math.round(v / step) * step).toFixed(digits))
  const position = $derived(log ? Math.log(value / min) / Math.log(max / min) : value)
  const text = $derived(`${Number(value.toFixed(digits))} ${unit}`)
</script>

<label class="grid">
  <span class="flex justify-between gap-2 text-sm">
    <span class="text-soft">{label}</span><span class="num font-medium">{text}</span>
  </span>
  <Range
    min={log ? 0 : min}
    max={log ? 1 : max}
    step={log ? 0.001 : step}
    value={position}
    aria-valuetext={text}
    {disabled}
    oninput={(e) => {
      const p = e.currentTarget.valueAsNumber
      value = log ? round(min * Math.pow(max / min, p)) : p
      onchange?.()
    }}
  />
</label>
