<script lang="ts">
  import { ArrowDown, ArrowUp, X } from '@lucide/svelte'
  import { untrack } from 'svelte'
  import { api, type Stream } from '../lib/api'
  import { saveStream } from '../lib/config'
  import { streamName } from '../lib/format'
  import { pick, t } from '../lib/i18n.svelte'
  import { live } from '../lib/live.svelte'
  import { restart } from '../lib/restart.svelte'
  import { build, parse, TYPES } from '../lib/source'
  import { errorText } from '../lib/toast.svelte'
  import Check from '../ui/Check.svelte'
  import Dialog from '../ui/Dialog.svelte'
  import Field from '../ui/Field.svelte'

  let { stream, onclose }: { stream: Stream | null; onclose: () => void } = $props()

  const defaults = (id: string) =>
    Object.fromEntries(
      (TYPES.find((x) => x.id === id)?.params ?? []).map((p) => [p.key, p.default]),
    )
  /** Without a form for it, people see the address itself. */
  const CUSTOM = 'custom'
  const start = untrack(() => {
    const found = stream ? parse(stream.source) : { type: 'spotify', fields: defaults('spotify') }
    return found ?? { type: CUSTOM, fields: {} as Record<string, string> }
  })

  let type = $state(start.type)
  let fields = $state<Record<string, string>>(start.fields)
  let address = $state(untrack(() => stream?.source ?? ''))
  const form = $derived(TYPES.find((x) => x.id === type))
  const source = $derived(type === CUSTOM ? address.trim() : build(type, fields))

  function choose(id: string) {
    // Starting from the form is the easiest way to write an address of one's own.
    if (id === CUSTOM && source) address = source
    fields = defaults(id)
    type = id
  }

  /** An ID is part of addresses, so it has no slashes either. */
  const NO_SPACES = '[^\\s\\/]+'
  let id = $state(untrack(() => stream?.id ?? ''))
  let name = $state(untrack(() => stream?.display_name ?? ''))
  let codec = $state(untrack(() => stream?.codec ?? 'opus'))
  let ownBuffer = $state(untrack(() => stream?.buffer_ms_overridden ?? false))
  let buffer = $state(untrack(() => stream?.buffer_ms ?? 1000))
  let ownChunk = $state(untrack(() => stream?.chunk_ms_overridden ?? false))
  let chunk = $state(untrack(() => stream?.chunk_ms ?? 20))
  let idle = $state(untrack(() => !!stream?.idle_timeout_ms))
  let idleAfter = $state(untrack(() => stream?.idle_timeout_ms ?? 3000))
  let silence = $state(untrack(() => stream?.silence_on_idle ?? false))

  // ----- The sources of a priority list
  const chain = $derived((fields.chain ?? '').split('/').filter(Boolean))
  const free = $derived(
    live.data.streams.filter((s) => !chain.includes(s.id) && s.id !== stream?.id),
  )
  const label = (id: string) => {
    const s = live.data.streams.find((s) => s.id === id)
    return s ? streamName(s) : id
  }
  const order = (next: string[]) => (fields.chain = next.join('/'))
  function move(i: number, by: number) {
    const next = [...chain]
    next.splice(i + by, 0, ...next.splice(i, 1))
    order(next)
  }

  let busy = $state(false)
  let problem = $state('')
  async function save(e: SubmitEvent) {
    e.preventDefault()
    if (!source) return
    busy = true
    problem = ''
    try {
      const text = saveStream(await api.configText(), stream?.id ?? null, {
        id: id.trim(),
        display_name: name.trim() || undefined,
        source,
        codec,
        buffer_ms: ownBuffer ? buffer : undefined,
        chunk_ms: ownChunk ? chunk : undefined,
        idle_timeout_ms: idle ? idleAfter : undefined,
        silence_on_idle: idle && silence ? true : undefined,
      })
      await api.saveConfigRaw(text)
      restart.needed = true
      onclose()
    } catch (e) {
      const twice = e instanceof Error && e.message === 'duplicate'
      problem = twice ? t('source.duplicate') : errorText(e)
    }
    busy = false
  }
</script>

<Dialog title={t(stream ? 'source.edit' : 'source.new')} {onclose}>
  <form id="source" class="grid gap-4" onsubmit={save}>
    <Field label={t('source.type')} hint={form ? pick(form.hint) : t('source.custom_hint')}>
      <select class="input" value={type} onchange={(e) => choose(e.currentTarget.value)}>
        {#each TYPES as x (x.id)}<option value={x.id}>{pick(x.label)}</option>{/each}
        <option value={CUSTOM}>{t('source.custom')}</option>
      </select>
    </Field>

    {#if type === 'meta'}
      <fieldset class="grid gap-2">
        <legend class="label mb-1">{t('source.chain')}</legend>
        <ol class="grid gap-1">
          {#each chain as entry, i (entry)}
            <li class="flex items-center gap-2 rounded-lg bg-raised pl-3">
              <span class="num text-sm text-soft">{i + 1}</span>
              <span class="min-w-0 grow truncate">{label(entry)}</span>
              <button
                type="button"
                class="icon-btn"
                disabled={!i}
                aria-label="{t('up')}: {label(entry)}"
                onclick={() => move(i, -1)}
              >
                <ArrowUp size={16} />
              </button>
              <button
                type="button"
                class="icon-btn"
                disabled={i === chain.length - 1}
                aria-label="{t('down')}: {label(entry)}"
                onclick={() => move(i, 1)}
              >
                <ArrowDown size={16} />
              </button>
              <button
                type="button"
                class="icon-btn"
                aria-label="{t('remove')}: {label(entry)}"
                onclick={() => order(chain.toSpliced(i, 1))}
              >
                <X size={16} />
              </button>
            </li>
          {/each}
        </ol>
        {#if free.length}
          <select
            class="input"
            aria-label={t('source.chain_add')}
            value=""
            onchange={(e) => order([...chain, e.currentTarget.value])}
          >
            <option value="" disabled>{t('source.chain_add')}</option>
            {#each free as s (s.id)}<option value={s.id}>{streamName(s)}</option>{/each}
          </select>
        {/if}
      </fieldset>
    {:else if form}
      {#each form.params as p (type + p.key)}
        {#if p.kind === 'switch'}
          <Check
            label={pick(p.label)}
            bind:checked={() => fields[p.key] === 'true', (on) => (fields[p.key] = String(on))}
          />
        {:else}
          <Field label={pick(p.label)} hint={p.hint && pick(p.hint)}>
            {#if p.kind === 'choice'}
              <select class="input" bind:value={fields[p.key]}>
                {#each p.options ?? [] as [value, text] (value)}
                  <option {value}>{pick(text)}</option>
                {/each}
              </select>
            {:else}
              <input
                class="input"
                inputmode={p.kind === 'number' ? 'numeric' : undefined}
                pattern={p.kind === 'number' ? '[0-9]+' : undefined}
                required={p.required}
                placeholder={p.placeholder}
                bind:value={fields[p.key]}
              />
            {/if}
          </Field>
        {/if}
      {/each}
    {:else}
      <Field label={t('source.address')}>
        <textarea class="input font-mono text-xs!" rows="3" required bind:value={address}
        ></textarea>
      </Field>
    {/if}

    <div class="grid gap-4 border-t border-line pt-4 sm:grid-cols-2">
      <Field label={t('name')}>
        <input class="input" bind:value={name} maxlength="60" />
      </Field>
      <Field label="ID" hint={t('source.id_hint')}>
        <input class="input font-mono" bind:value={id} required pattern={NO_SPACES} />
      </Field>
      <Field label={t('source.codec')}>
        <select class="input" bind:value={codec}>
          <option value="opus">Opus</option>
          <option value="flac">FLAC ({t('source.lossless')})</option>
          <option value="pcm">PCM ({t('source.uncompressed')})</option>
        </select>
      </Field>
    </div>

    <details class="grid gap-3">
      <summary class="label">{t('advanced')}</summary>
      <div class="mt-3 grid gap-3">
        <Check label={t('source.own_buffer')} bind:checked={ownBuffer} />
        {#if ownBuffer}
          <Field label="{t('tuning.buffer')} (ms)">
            <input
              class="input num"
              type="number"
              min="20"
              max="10000"
              required
              bind:value={buffer}
            />
          </Field>
        {/if}
        <Check label={t('source.own_chunk')} bind:checked={ownChunk} />
        {#if ownChunk}
          <Field label="{t('tuning.chunk')} (ms)">
            <select class="input" bind:value={chunk}>
              {#each [...new Set([10, 20, 40, 60, chunk])].toSorted((a, b) => a - b) as ms (ms)}
                <option value={ms}>{ms}</option>
              {/each}
            </select>
          </Field>
        {/if}
        <Check label={t('source.idle')} hint={t('source.idle_hint')} bind:checked={idle} />
        {#if idle}
          <Field label="{t('source.idle_after')} (ms)">
            <input
              class="input num"
              type="number"
              min="100"
              max="3600000"
              required
              bind:value={idleAfter}
            />
          </Field>
          <Check
            label={t('source.silence')}
            hint={t('source.silence_hint')}
            bind:checked={silence}
          />
        {/if}
        {#if source}
          <p class="label">{t('source.address')}</p>
          <code class="rounded-lg bg-raised p-3 text-xs break-all">{source}</code>
        {/if}
      </div>
    </details>
    {#if problem}<p class="text-sm text-bad" role="alert">{problem}</p>{/if}
  </form>
  {#snippet footer()}
    <button form="source" class="btn btn-primary" disabled={busy || !source}>{t('save')}</button>
  {/snippet}
</Dialog>
