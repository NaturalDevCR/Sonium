<script lang="ts">
  let {
    label,
    hint,
    checked = $bindable(),
    disabled = false,
    onchange,
  }: {
    label: string
    hint?: string
    checked: boolean
    disabled?: boolean
    onchange?: () => void
  } = $props()
</script>

<label class="flex min-h-10 items-center gap-3 {disabled ? 'opacity-60' : ''}">
  <input type="checkbox" class="switch" bind:checked {disabled} {onchange} />
  <span>
    {label}
    {#if hint}<span class="hint block">{hint}</span>{/if}
  </span>
</label>
