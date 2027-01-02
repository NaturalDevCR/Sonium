<script lang="ts">
  import { Pencil, Radar, Trash2 } from '@lucide/svelte'
  import { api, type Client, type ScanResult } from '../lib/api'
  import { clientName, micros } from '../lib/format'
  import { t } from '../lib/i18n.svelte'
  import { live } from '../lib/live.svelte'
  import { online } from '../lib/model'
  import { session } from '../lib/session.svelte'
  import { attempt } from '../lib/toast.svelte'
  import { ask } from '../ui/ask.svelte'
  import Dialog from '../ui/Dialog.svelte'
  import Empty from '../ui/Empty.svelte'
  import Field from '../ui/Field.svelte'

  const operator = $derived(session.can('operator'))
  const clients = $derived(
    live.data.clients.toSorted(
      (a, b) => Number(online(b)) - Number(online(a)) || clientName(a).localeCompare(clientName(b)),
    ),
  )
  const zone = (c: Client) => live.data.groups.find((g) => g.id === c.group_id)?.name ?? '–'

  let editing = $state<Client | null>(null)
  let name = $state('')
  let latency = $state(0)
  function edit(c: Client) {
    name = c.display_name ?? ''
    latency = c.latency_ms
    editing = c
  }
  async function save(e: SubmitEvent) {
    e.preventDefault()
    const c = editing!
    const worked = await attempt(async () => {
      if (name.trim() !== (c.display_name ?? '')) await api.setClientName(c.id, name.trim() || null)
      if (latency !== c.latency_ms) await api.setLatency(c.id, Math.round(latency))
    }, t('saved'))
    if (worked) editing = null
  }
  async function forget(c: Client) {
    if (await ask(t('speaker.forget_ask', { name: clientName(c) }), t('speaker.forget')))
      await attempt(() => api.deleteClient(c.id))
  }

  let scanning = $state(false)
  let subnet = $state('')
  let busy = $state(false)
  let found = $state.raw<ScanResult[] | null>(null)
  async function openScan() {
    found = null
    scanning = true
    if (!subnet) await attempt(async () => (subnet = (await api.localSubnet()).cidr ?? ''))
  }
  async function scan(e: SubmitEvent) {
    e.preventDefault()
    busy = true
    await attempt(async () => (found = await api.scanSubnet(subnet)))
    busy = false
  }
</script>

<header class="flex flex-wrap items-center gap-3">
  <h1 class="grow">{t('nav.speakers')}</h1>
  {#if session.can('admin')}
    <button class="btn" onclick={openScan}><Radar size={18} />{t('scan')}</button>
  {/if}
</header>

{#if clients.length}
  <div class="panel overflow-x-auto">
    <table class="table">
      <thead>
        <tr>
          <th>{t('name')}</th>
          <th>{t('zone')}</th>
          <th>{t('sound')}</th>
          <th>{t('speaker.latency')}</th>
          <th>{t('speaker.device')}</th>
          <th><span class="sr-only">{t('edit')}</span></th>
        </tr>
      </thead>
      <tbody>
        {#each clients as c (c.id)}
          {const report = $derived(c.dsp.report)}
          <tr>
            <td>
              <span class="flex items-center gap-2 whitespace-nowrap">
                <span class="size-2 rounded-full {online(c) ? 'bg-good' : 'bg-soft/50'}"></span>
                <span class="font-medium">{clientName(c)}</span>
                {#if !online(c)}<span class="hint">{t('offline')}</span>{/if}
              </span>
            </td>
            <td class="whitespace-nowrap">{zone(c)}</td>
            <td class="whitespace-nowrap">
              <a
                class="font-medium text-accent hover:underline"
                href="/speakers/{encodeURIComponent(c.id)}"
              >
                {c.dsp.enabled ? t('dsp.on') : t('dsp.off')}
              </a>
              {#if report?.active}
                <span class="num hint ml-1">{micros(report.latency_us)}</span>
              {:else if c.dsp.enabled && report?.error}
                <span class="ml-1 text-sm text-bad">{t('error')}</span>
              {:else if online(c) && !c.dsp.supported}
                <span class="hint ml-1">{t('dsp.unsupported_short')}</span>
              {/if}
            </td>
            <td class="num">{c.latency_ms} ms</td>
            <td class="hint whitespace-nowrap">{c.os} {c.arch} · {c.remote_addr}</td>
            <td>
              <span class="flex justify-end">
                {#if operator}
                  <button
                    class="icon-btn"
                    aria-label="{t('edit')}: {clientName(c)}"
                    onclick={() => edit(c)}
                  >
                    <Pencil size={17} />
                  </button>
                  {#if !online(c)}
                    <button
                      class="icon-btn"
                      aria-label="{t('speaker.forget')}: {clientName(c)}"
                      onclick={() => forget(c)}
                    >
                      <Trash2 size={17} />
                    </button>
                  {/if}
                {/if}
              </span>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{:else}
  <div class="panel"><Empty text={t('speakers.empty')} /></div>
{/if}

{#if editing}
  <Dialog title={clientName(editing)} onclose={() => (editing = null)}>
    <form class="grid gap-4" onsubmit={save}>
      <Field label={t('name')}>
        <input class="input" bind:value={name} placeholder={editing.hostname} maxlength="60" />
      </Field>
      <Field label="{t('speaker.latency')} (ms)" hint={t('speaker.latency_hint')}>
        <input
          class="input num"
          type="number"
          bind:value={latency}
          min="-2000"
          max="5000"
          step="1"
          required
        />
      </Field>
      <button class="btn btn-primary justify-self-end">{t('save')}</button>
    </form>
  </Dialog>
{/if}

{#if scanning}
  <Dialog title={t('scan')} onclose={() => (scanning = false)}>
    <p class="hint">{t('scan.hint')}</p>
    <form class="flex items-end gap-2" onsubmit={scan}>
      <Field label={t('scan.subnet')} class="grow">
        <input class="input num" bind:value={subnet} required placeholder="192.168.1.0/24" />
      </Field>
      <button class="btn btn-primary" disabled={busy}>
        {t(busy ? 'scan.busy' : 'scan.start')}
      </button>
    </form>
    {#if found}
      {#if found.length}
        <ul class="grid gap-1" role="status">
          {#each found as r (r.addr + r.port)}
            <li class="num flex justify-between gap-3">
              {r.addr}:{r.port}
              <span class="hint">{r.is_sonium ? 'Sonium' : t('scan.other')}</span>
            </li>
          {/each}
        </ul>
      {:else}
        <p role="status">{t('scan.none')}</p>
      {/if}
    {/if}
  </Dialog>
{/if}
