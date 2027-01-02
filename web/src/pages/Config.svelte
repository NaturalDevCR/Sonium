<script lang="ts">
  import { parse } from 'smol-toml'
  import { api } from '../lib/api'
  import { t } from '../lib/i18n.svelte'
  import { restart } from '../lib/restart.svelte'
  import { attempt } from '../lib/toast.svelte'

  let text = $state('')
  let saved = $state<string | null>(null)
  let busy = $state(false)
  attempt(async () => (text = saved = await api.configText()))

  const problem = $derived.by(() => {
    try {
      parse(text)
      return ''
    } catch (e) {
      return String((e as Error).message)
    }
  })

  async function save() {
    busy = true
    const now = text
    if (await attempt(() => api.saveConfigRaw(now), t('saved'))) {
      saved = now
      restart.needed = true
    }
    busy = false
  }

  /** The editor is large, so only people who need it load it. */
  function editor(node: HTMLElement) {
    let destroy = () => {}
    let gone = false
    import('../lib/editor').then(({ createEditor }) => {
      if (gone) return
      destroy = createEditor(node, text, (next) => (text = next), t('settings.config'))
    })
    return () => {
      gone = true
      destroy()
    }
  }
  let version = $state(0)
  function reset() {
    text = saved!
    version++
  }
</script>

<div class="flex flex-wrap items-center gap-3">
  <p class="hint grow">{t('config.hint')}</p>
  <button class="btn" onclick={reset} disabled={text === saved}>{t('undo')}</button>
  <button class="btn btn-primary" onclick={save} disabled={busy || text === saved || !!problem}>
    {t('save')}
  </button>
</div>
{#if problem}
  <pre class="overflow-x-auto rounded-lg bg-bad-soft p-3 text-xs" role="alert">{problem}</pre>
{/if}
{#if saved !== null}
  {#key version}
    <div class="panel overflow-hidden" {@attach (node) => editor(node as HTMLElement)}></div>
  {/key}
{/if}
