<script lang="ts">
  import { AudioLines, CircleCheck, CircleX, Download, TriangleAlert } from '@lucide/svelte'
  import { api, type Diagnosis, type Finding } from '../lib/api'
  import { explain, findingTitle, verdict } from '../lib/findings'
  import { streamName } from '../lib/format'
  import { pick, t } from '../lib/i18n.svelte'
  import { live } from '../lib/live.svelte'
  import { members, online, zoneStream } from '../lib/model'
  import { attempt, errorText } from '../lib/toast.svelte'
  import { ask } from '../ui/ask.svelte'
  import Field from '../ui/Field.svelte'

  /** How long a zone is watched. */
  const SECONDS = 60
  /** Twelve clicks, and the time until speakers hear them. */
  const CLICKS_MS = 15_000

  // ── Everything ──────────────────────────────────────────────────────────
  let now = $state.raw<Diagnosis | null>(null)
  let problem = $state('')
  async function look() {
    try {
      now = await api.diagnose()
      problem = ''
    } catch (e) {
      problem = errorText(e)
    }
  }
  $effect(() => {
    if (!live.connected) return
    look()
    const timer = setInterval(() => !document.hidden && look(), 5000)
    return () => clearInterval(timer)
  })

  /** What can be done about it from here. Nothing happens without a click. */
  async function fix(text: string, action: string, work: () => Promise<unknown>) {
    if (!(await ask(text, action))) return
    await attempt(work, t('saved'))
    await look()
  }
  const bypass = ({ subject: { id, name } }: Finding) =>
    fix(t('diagnose.dsp_ask', { name }), t('diagnose.dsp_off'), async () => {
      const { settings } = await api.dsp(id)
      await api.setDsp(id, false, settings)
    })
  const unshift = ({ subject: { id, name } }: Finding) =>
    fix(t('diagnose.latency_ask', { name }), t('diagnose.latency_zero'), () =>
      api.setLatency(id, 0),
    )
  async function restart() {
    if (await ask(t('restart.ask'), t('restart')))
      await attempt(() => api.restartServer(), t('restart.asked'))
  }

  // ── One zone ────────────────────────────────────────────────────────────
  const zones = $derived(live.data.groups.filter((g) => members(live.data, g).some(online)))
  let chosen = $state('')
  const zone = $derived(zones.find((g) => g.id === chosen) ?? zones[0])
  const source = $derived(zone && zoneStream(live.data, zone))
  const speakers = $derived(zone ? members(live.data, zone).filter(online) : [])

  let started = $state<number | null>(null)
  let elapsed = $state(0)
  let result = $state.raw<(Diagnosis & { zone: string }) | null>(null)
  const done = $derived(result !== null && started === null)
  $effect(() => {
    if (started === null || !zone) return
    const [begin, id, name] = [started, zone.id, zone.name]
    let polled = 0
    const timer = setInterval(async () => {
      const seconds = Math.floor((performance.now() - begin) / 1000)
      elapsed = Math.min(seconds, SECONDS)
      const last = seconds >= SECONDS
      if (!last && seconds < polled + 4) return
      polled = seconds
      if (last) clearInterval(timer)
      const worked = await attempt(async () => {
        const check = await api.diagnoseZone(id, Math.max(1, elapsed))
        if (started === begin) result = { ...check, zone: name }
      })
      if ((last || !worked) && started === begin) started = null
    }, 250)
    return () => clearInterval(timer)
  })
  function watch() {
    result = null
    elapsed = 0
    started = performance.now()
  }

  let clicks = $state.raw<{ id: string; speakers: string[] } | null>(null)
  async function click(ids: string[]) {
    await attempt(async () => {
      const { id } = await api.playClicks(ids)
      const mine = { id, speakers: ids }
      clicks = mine
      setTimeout(() => clicks === mine && (clicks = null), CLICKS_MS)
    })
  }
  async function quiet() {
    const id = clicks!.id
    clicks = null
    await attempt(() => api.stopMedia(id))
  }

  let reporting = $state(false)
  async function report() {
    reporting = true
    await attempt(() => api.downloadReport())
    reporting = false
  }
  const percent = (part: number, of: number) => (of ? `${Math.round((100 * part) / of)} %` : '–')
</script>

{#snippet finding(f: Finding)}
  <li class="flex gap-3 p-4">
    {#if f.severity === 'error'}
      <CircleX size={20} class="mt-0.5 shrink-0 text-bad" aria-label={t('diagnose.error')} />
    {:else}
      <TriangleAlert
        size={20}
        class="mt-0.5 shrink-0 text-warn"
        aria-label={t('diagnose.warning')}
      />
    {/if}
    <div class="grid grow gap-1">
      <p class="font-medium">
        {#if f.subject.name}{f.subject.name}:{/if}
        {findingTitle(f, pick)}
      </p>
      <p class="max-w-prose text-sm break-words text-soft">{explain(f, pick)}</p>
      <div class="mt-1 flex flex-wrap gap-2 empty:hidden">
        {#if f.code === 'device_slow' && f.evidence.dsp}
          <button class="btn" onclick={() => bypass(f)}>{t('diagnose.dsp_off')}</button>
        {:else if f.code === 'out_of_sync' && f.evidence.latency_ms}
          <button class="btn" onclick={() => unshift(f)}>{t('diagnose.latency_zero')}</button>
        {:else if f.code === 'restart_pending'}
          <button class="btn" onclick={restart}>{t('restart')}</button>
        {:else if f.code === 'restore_rolled_back'}
          <a class="btn" href="/settings/backups">{t('settings.backups')}</a>
        {:else if f.code === 'disk_low'}
          <a class="btn" href="/settings/logs">{t('settings.logs')}</a>
        {:else if f.code === 'zone_without_source'}
          <a class="btn" href="/">{t('nav.zones')}</a>
        {:else if f.code === 'dsp_failed'}
          <a class="btn" href="/speakers/{encodeURIComponent(f.subject.id)}">{t('sound')}</a>
        {/if}
        {#if f.code === 'source_program_missing'}
          <a class="btn" href="/settings">{t('system.tools')}</a>
        {/if}
        {#if f.subject.kind === 'source' || f.code === 'late_audio'}
          <a class="btn" href="/sources">{t('nav.sources')}</a>
        {/if}
      </div>
    </div>
  </li>
{/snippet}

<section class="grid gap-3">
  <div class="flex flex-wrap items-end justify-between gap-3">
    <div class="max-w-prose">
      <h2>{t('diagnose.now')}</h2>
      <p class="hint mt-1">{t('diagnose.now_hint')}</p>
    </div>
    <button class="btn" disabled={reporting} onclick={report} title={t('diagnose.report_hint')}>
      <Download size={17} />{t('diagnose.report')}
    </button>
  </div>
  {#if problem}<p class="text-bad" role="alert">{problem}</p>{/if}
  {#if now}
    <div class="panel" role="status">
      {#if now.findings.length}
        <ul class="divide-y divide-line">
          {#each now.findings as f (f.code + f.subject.id)}{@render finding(f)}{/each}
        </ul>
      {:else}
        <p class="flex items-center gap-3 p-4 font-medium">
          <CircleCheck size={20} class="text-good" />{t('diagnose.fine')}
        </p>
      {/if}
    </div>
  {/if}
</section>

<section class="grid gap-3">
  <div class="max-w-prose">
    <h2>{t('diagnose.zone')}</h2>
    <p class="hint mt-1">{t('diagnose.zone_hint')}</p>
  </div>
  {#if zone}
    <div class="panel grid gap-4 p-4">
      <div class="flex flex-wrap items-end gap-3">
        <Field label={t('zone')} class="min-w-48 grow sm:max-w-xs">
          <select
            class="input"
            value={zone.id}
            disabled={started !== null}
            onchange={(e) => {
              chosen = e.currentTarget.value
              result = null
            }}
          >
            {#each zones as g (g.id)}<option value={g.id}>{g.name}</option>{/each}
          </select>
        </Field>
        {#if started === null}
          <button class="btn btn-primary" disabled={source?.status !== 'playing'} onclick={watch}>
            {t('diagnose.start')}
          </button>
        {:else}
          <button class="btn" onclick={() => (started = null)}>{t('cancel')}</button>
        {/if}
      </div>
      {#if started !== null}
        <div class="grid gap-1.5" role="status">
          <progress max={SECONDS} value={elapsed} aria-label={t('diagnose.watching')}></progress>
          <p class="num hint">{t('diagnose.left', { seconds: SECONDS - elapsed })}</p>
        </div>
      {:else if source?.status !== 'playing'}
        <p class="hint">
          {source ? t('diagnose.silent', { source: streamName(source) }) : t('diagnose.no_source')}
        </p>
      {/if}

      {#if result}
        {#if done}
          {const outcome = $derived(verdict(result.speakers, result.findings))}
          <p class="flex items-center gap-3 font-medium" role="status">
            {#if outcome === 'good'}<CircleCheck size={20} class="text-good" />
            {:else}<TriangleAlert size={20} class="text-warn" />{/if}
            {t(`diagnose.result.${outcome}`, { zone: result.zone })}
          </p>
          {#if result.findings.length}
            <ul class="divide-y divide-line rounded-lg border border-line">
              {#each result.findings as f (f.code + f.subject.id)}{@render finding(f)}{/each}
            </ul>
          {/if}
        {/if}
        <div class="overflow-x-auto">
          <table class="table num text-sm">
            <thead>
              <tr>
                <th>{t('speaker')}</th>
                <th>{t('diagnose.late')}</th>
                <th>{t('diagnose.device')}</th>
                <th>{t('sync.jitter')}</th>
                <th>{t('diagnose.lowest')}</th>
                <th>{t('diagnose.off_schedule')}</th>
              </tr>
            </thead>
            <tbody>
              {#each result.speakers.filter((s) => s.connected) as s (s.id)}
                <tr>
                  <td class="font-medium">{s.name}</td>
                  <td class={s.late_intervals ? 'text-bad' : ''}>
                    {percent(s.late_intervals, s.intervals)}
                  </td>
                  <td class={s.device_intervals ? 'text-bad' : ''}>
                    {percent(s.device_intervals, s.intervals)}
                  </td>
                  {#if s.intervals}
                    <td>{s.jitter_ms} ms</td>
                    <td>{s.lowest_queue_ms} / {s.buffer_ms} ms</td>
                    <td>{s.error_ms} ms</td>
                  {:else}<td>–</td><td>–</td><td>–</td>{/if}
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}

      <div class="grid gap-3 border-t border-line pt-4">
        <div class="max-w-prose">
          <h3 class="font-medium">{t('diagnose.clicks')}</h3>
          <p class="hint mt-1">{t('diagnose.clicks_hint')}</p>
        </div>
        <div class="flex flex-wrap gap-2">
          {#if clicks}
            <button class="btn btn-primary" onclick={quiet}>{t('diagnose.stop')}</button>
          {:else}
            <button
              class="btn"
              disabled={speakers.length < 2}
              onclick={() => click(speakers.map((c) => c.id))}
            >
              <AudioLines size={17} />{t('diagnose.together')}
            </button>
          {/if}
          {#each speakers as c (c.id)}
            {const name = $derived(c.display_name || c.hostname)}
            <button
              class="btn"
              disabled={!!clicks}
              aria-label={t('diagnose.only', { name })}
              onclick={() => click([c.id])}
            >
              {name}
            </button>
          {/each}
        </div>
      </div>
    </div>
  {:else}
    <p class="hint">{t('diagnose.nobody')}</p>
  {/if}
</section>
