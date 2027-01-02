<script lang="ts">
  import type { DspBand } from '../lib/api'
  import { t } from '../lib/i18n.svelte'
  import { parseFilters } from '../lib/rew'
  import Dialog from '../ui/Dialog.svelte'
  import Field from '../ui/Field.svelte'

  let {
    onclose,
    ontake,
  }: { onclose: () => void; ontake: (bands: DspBand[], preamp: number | undefined) => void } =
    $props()

  let text = $state('')
  const found = $derived(parseFilters(text))
  const clampGain = (db: number) => Math.min(12, Math.max(-24, db))
</script>

<Dialog title={t('import.title')} {onclose}>
  <p class="hint">{t('import.hint')}</p>
  <input
    type="file"
    accept=".txt,.cfg,.req,text/plain"
    aria-label={t('import.file')}
    class="text-sm file:btn file:mr-3"
    onchange={async (e) => (text = (await e.currentTarget.files?.[0]?.text()) ?? text)}
  />
  <Field label={t('import.text')}>
    <textarea
      class="input font-mono text-xs! leading-relaxed"
      rows="9"
      spellcheck="false"
      placeholder="Filter 1: ON PK Fc 63.0 Hz Gain -5.0 dB Q 4.00"
      bind:value={text}></textarea>
  </Field>
  {#if text.trim()}
    <div role="status" class="grid gap-1">
      <p class="font-medium">
        {t('import.found', { n: found.bands.length })}
        {#if found.preamp !== undefined}
          · {t('sound.preamp')} {found.preamp} dB
        {/if}
      </p>
      {#each found.problems as p, i (i)}
        <p class="text-sm text-warn">{t(`import.${p.why}`, { line: p.line })}</p>
      {/each}
    </div>
  {/if}
  {#snippet footer()}
    <button
      class="btn btn-primary"
      disabled={!found.bands.length}
      onclick={() =>
        ontake(found.bands, found.preamp === undefined ? undefined : clampGain(found.preamp))}
    >
      {t('import.take')}
    </button>
  {/snippet}
</Dialog>
