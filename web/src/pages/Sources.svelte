<script lang="ts">
  import { Pencil, Plus, SlidersHorizontal, Trash2 } from '@lucide/svelte'
  import { api, type Stream } from '../lib/api'
  import { removeStream } from '../lib/config'
  import { streamName } from '../lib/format'
  import { pick, t } from '../lib/i18n.svelte'
  import { live } from '../lib/live.svelte'
  import { restart } from '../lib/restart.svelte'
  import { session } from '../lib/session.svelte'
  import { parse, TYPES } from '../lib/source'
  import { attempt } from '../lib/toast.svelte'
  import { ask } from '../ui/ask.svelte'
  import Empty from '../ui/Empty.svelte'
  import Level from '../ui/Level.svelte'
  import Restart from '../ui/Restart.svelte'
  import State from '../ui/State.svelte'
  import SourceEq from './SourceEq.svelte'
  import SourceForm from './SourceForm.svelte'

  const d = $derived(live.data)
  const admin = $derived(session.can('admin'))
  /** A source, or "new". */
  let editing = $state<Stream | 'new' | null>(null)
  let equalizer = $state<string | null>(null)

  function kind(s: Stream) {
    const found = parse(s.source)
    return found ? pick(TYPES.find((t) => t.id === found.type)!.label) : t('source.custom')
  }
  async function remove(s: Stream) {
    if (!(await ask(t('source.delete_ask', { name: streamName(s) }), t('delete')))) return
    const worked = await attempt(async () =>
      api.saveConfigRaw(removeStream(await api.configText(), s.id)),
    )
    if (worked) restart.needed = true
  }
</script>

<header class="flex flex-wrap items-center gap-3">
  <h1 class="grow">{t('nav.sources')}</h1>
  {#if admin}
    <button class="btn" onclick={() => (editing = 'new')}>
      <Plus size={18} />{t('source.new')}
    </button>
  {/if}
</header>
<Restart />

{#if d.streams.length}
  <div class="grid gap-3">
    {#each d.streams as s (s.id)}
      <section class="panel grid gap-3 p-4" aria-label={streamName(s)}>
        <div class="flex flex-wrap items-center gap-x-4 gap-y-2">
          <div class="min-w-0 grow">
            <h2 class="truncate">{streamName(s)}</h2>
            <p class="num hint truncate">
              {kind(s)} · {s.codec.toUpperCase()} · {s.format} · {s.buffer_ms} ms
            </p>
          </div>
          <State stream={s} />
          <div class="flex">
            <button
              class="icon-btn {s.eq_enabled && s.eq_bands?.some((b) => b.enabled)
                ? 'text-accent!'
                : ''}"
              aria-expanded={equalizer === s.id}
              aria-label="{t('sound.eq')}: {streamName(s)}"
              title={t('sound.eq')}
              onclick={() => (equalizer = equalizer === s.id ? null : s.id)}
            >
              <SlidersHorizontal size={18} />
            </button>
            {#if admin}
              <button
                class="icon-btn"
                aria-label="{t('edit')}: {streamName(s)}"
                onclick={() => (editing = s)}
              >
                <Pencil size={18} />
              </button>
              <button
                class="icon-btn"
                aria-label="{t('delete')}: {streamName(s)}"
                onclick={() => remove(s)}
              >
                <Trash2 size={18} />
              </button>
            {/if}
          </div>
        </div>
        <Level stream={s.id} />
        {#if equalizer === s.id}<SourceEq stream={s} />{/if}
      </section>
    {/each}
  </div>
{:else}
  <div class="panel"><Empty text={t('sources.empty')} /></div>
{/if}

{#if editing}
  <SourceForm stream={editing === 'new' ? null : editing} onclose={() => (editing = null)} />
{/if}
