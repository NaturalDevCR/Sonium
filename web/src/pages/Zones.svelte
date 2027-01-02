<script lang="ts">
  import { Ellipsis, Plus, SlidersHorizontal } from '@lucide/svelte'
  import { api, type Client, type Group } from '../lib/api'
  import { clientName, span, streamName } from '../lib/format'
  import { t } from '../lib/i18n.svelte'
  import { live } from '../lib/live.svelte'
  import { groupVolumes, mean, members, online, zoneStream } from '../lib/model'
  import { session } from '../lib/session.svelte'
  import { attempt } from '../lib/toast.svelte'
  import { ask } from '../ui/ask.svelte'
  import Dialog from '../ui/Dialog.svelte'
  import Empty from '../ui/Empty.svelte'
  import Field from '../ui/Field.svelte'
  import Level from '../ui/Level.svelte'
  import NowPlaying from '../ui/NowPlaying.svelte'
  import State from '../ui/State.svelte'
  import Volume from '../ui/Volume.svelte'

  const d = $derived(live.data)
  const operator = $derived(session.can('operator'))
  const admin = $derived(session.can('admin'))
  const loose = $derived(
    d.clients.filter((c) => !d.groups.some((g) => g.client_ids.includes(c.id))),
  )

  let creating = $state(false)
  let editing = $state<Group | null>(null)
  let name = $state('')
  let stream = $state('')

  function create() {
    name = ''
    stream = d.streams[0]?.id ?? ''
    creating = true
  }
  async function submit(e: SubmitEvent) {
    e.preventDefault()
    const id = editing?.id
    const worked = await attempt(() =>
      id ? api.renameGroup(id, name) : api.createGroup(name, stream),
    )
    if (worked) creating = !!(editing = null)
  }
  async function remove() {
    const zone = editing!
    if (!(await ask(t('zone.delete_ask', { name: zone.name }), t('delete')))) return
    if (await attempt(() => api.deleteGroup(zone.id))) editing = null
  }
  const setVolume = (c: Client, volume: number, muted: boolean) =>
    attempt(() => api.setVolume(c.id, volume, muted))

  /** The volumes from before somebody began to move the slider of a zone. */
  let before: { zone: string; volumes: number[]; until: number } | null = null
  function setZone(zone: string, clients: Client[], volume: number, muted: boolean) {
    if (
      before?.zone !== zone ||
      before.until < Date.now() ||
      before.volumes.length !== clients.length
    )
      before = { zone, volumes: clients.map((c) => c.volume), until: 0 }
    before.until = Date.now() + 1500
    const volumes = groupVolumes(before.volumes, volume)
    return attempt(() =>
      Promise.all(clients.map((c, i) => api.setVolume(c.id, volumes[i]!, muted))),
    )
  }
</script>

<header class="flex flex-wrap items-center gap-x-4 gap-y-2">
  <div class="grow">
    <h1>{t('nav.zones')}</h1>
    <p class="num hint mt-1">
      {t('zones.summary', {
        online: d.clients.filter(online).length,
        all: d.clients.length,
        uptime: span(d.uptime),
      })}
    </p>
  </div>
  {#if admin}
    <button class="btn" onclick={create} disabled={!d.streams.length}>
      <Plus size={18} />{t('zone.new')}
    </button>
  {/if}
</header>

{#snippet speaker(c: Client, group: Group | null)}
  <li class="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-2 border-t border-line py-2">
    <span class="flex min-w-0 items-center gap-2">
      <span class="size-2 shrink-0 rounded-full {online(c) ? 'bg-good' : 'bg-soft/50'}"></span>
      <span class="truncate text-sm font-medium">{clientName(c)}</span>
      {#if !online(c)}<span class="hint shrink-0">{t('offline')}</span>{/if}
      {#if group && online(c) && c.playback_id && c.playback_id !== zoneStream(d, group)?.id}
        {const other = $derived(d.playbacks[c.playback_id])}
        {#if other}
          <span class="hint truncate">{other.metadata?.title || streamName(other)}</span>
        {/if}
      {/if}
    </span>
    <span class="flex items-center">
      {#if operator && d.groups.length > (group ? 1 : 0)}
        <select
          class="input w-32! border-transparent! bg-transparent! shadow-none! text-soft!"
          aria-label="{t('zone')}: {clientName(c)}"
          value={group?.id ?? ''}
          onchange={(e) => {
            const to = e.currentTarget.value
            attempt(() => api.setGroup(c.id, to))
          }}
        >
          {#if !group}<option value="" disabled>{t('zone.choose')}</option>{/if}
          {#each d.groups as g (g.id)}<option value={g.id}>{g.name}</option>{/each}
        </select>
      {/if}
      <a
        class="icon-btn {c.dsp.enabled ? 'text-accent!' : ''}"
        href="/speakers/{encodeURIComponent(c.id)}"
        aria-label="{t('sound')}: {clientName(c)}"
        title={t('sound')}
      >
        <SlidersHorizontal size={17} />
      </a>
    </span>
    <div class="col-span-2">
      <Volume
        label={clientName(c)}
        volume={c.volume}
        muted={c.muted}
        disabled={!operator}
        onset={(volume, muted) => setVolume(c, volume, muted)}
      />
    </div>
  </li>
{/snippet}

{#if d.groups.length}
  <div class="grid gap-4 md:grid-cols-2 2xl:grid-cols-3">
    {#each d.groups as group (group.id)}
      {const clients = $derived(members(d, group))}
      {const playing = $derived(zoneStream(d, group))}
      <section class="panel grid content-start gap-3 p-4" aria-label={group.name}>
        <div class="flex min-h-9 items-center gap-3">
          <h2 class="min-w-0 grow truncate">{group.name}</h2>
          {#if playing}<State stream={playing} />{/if}
          {#if admin}
            <button
              class="icon-btn -mr-2"
              aria-label="{t('edit')}: {group.name}"
              onclick={() => ((name = group.name), (editing = group))}
            >
              <Ellipsis size={18} />
            </button>
          {/if}
        </div>
        {#if playing}
          <Level stream={playing.id} />
          <NowPlaying stream={playing} />
        {/if}
        {#if playing?.temporary}
          <div
            class="flex flex-wrap items-center justify-between gap-2 rounded-lg bg-raised p-2 pl-3"
          >
            <span class="text-sm">{t('zone.played_by', { name: streamName(playing) })}</span>
            {#if operator}
              <button
                class="btn"
                onclick={() => attempt(() => api.leavePlayback(playing.id, group.client_ids))}
              >
                {t('zone.back')}
              </button>
            {/if}
          </div>
        {/if}
        {#if operator}
          <select
            class="input"
            aria-label="{t('source')}: {group.name}"
            value={group.stream_id}
            onchange={(e) => {
              const to = e.currentTarget.value
              attempt(() => api.setGroupStream(group.id, to))
            }}
          >
            {#if !d.streams.some((s) => s.id === group.stream_id)}
              <option value={group.stream_id} disabled>{group.stream_id}</option>
            {/if}
            {#each d.streams as s (s.id)}<option value={s.id}>{streamName(s)}</option>{/each}
          </select>
        {/if}
        {#if clients.length > 1}
          <div>
            <p class="label">{t('zone.volume')}</p>
            <Volume
              label={group.name}
              volume={mean(clients.map((c) => c.volume))}
              muted={clients.every((c) => c.muted)}
              disabled={!operator}
              onset={(volume, muted) => setZone(group.id, clients, volume, muted)}
            />
          </div>
        {/if}
        {#if clients.length}
          <ul>
            {#each clients as c (c.id)}{@render speaker(c, group)}{/each}
          </ul>
        {:else}
          <p class="hint">{t('zone.empty')}</p>
        {/if}
      </section>
    {/each}
  </div>
{:else}
  <div class="panel"><Empty text={t('zones.empty')} /></div>
{/if}
{#if loose.length}
  <section class="panel grid gap-2 p-4">
    <h2>{t('zones.loose')}</h2>
    <ul>
      {#each loose as c (c.id)}{@render speaker(c, null)}{/each}
    </ul>
  </section>
{/if}

{#if creating || editing}
  <Dialog
    title={editing ? t('zone.edit') : t('zone.new')}
    onclose={() => (creating = !!(editing = null))}
  >
    <form class="grid gap-4" onsubmit={submit}>
      <Field label={t('name')}>
        <input class="input" bind:value={name} required maxlength="60" />
      </Field>
      {#if !editing}
        <Field label={t('source')}>
          <select class="input" bind:value={stream} required>
            {#each d.streams as s (s.id)}<option value={s.id}>{streamName(s)}</option>{/each}
          </select>
        </Field>
      {/if}
      <div class="flex justify-between gap-2">
        {#if editing}
          <button type="button" class="btn btn-bad" onclick={remove}>{t('delete')}</button>
        {/if}
        <button class="btn btn-primary ml-auto">{t('save')}</button>
      </div>
    </form>
  </Dialog>
{/if}
