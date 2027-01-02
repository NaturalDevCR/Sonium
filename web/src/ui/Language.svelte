<script lang="ts">
  import { Languages } from '@lucide/svelte'
  import { LANGUAGES, lang, t, type Code } from '../lib/i18n.svelte'

  let { class: extra = '' }: { class?: string } = $props()
</script>

<label class="relative inline-flex items-center {extra}">
  <Languages size={17} class="pointer-events-none absolute left-2.5 text-soft" aria-hidden="true" />
  <select
    class="input pl-9!"
    aria-label={t('language')}
    bind:value={() => lang.code, (code: Code) => lang.set(code)}
  >
    {#each Object.entries(LANGUAGES) as [code, name] (code)}
      <option value={code} lang={code}>{name}</option>
    {/each}
  </select>
</label>
