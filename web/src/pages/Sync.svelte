<script lang="ts">
  import type { HealthReport } from '../lib/api'
  import { clientName, micros } from '../lib/format'
  import { t } from '../lib/i18n.svelte'
  import { live } from '../lib/live.svelte'
  import { online, syncState, type Sync } from '../lib/model'
  import Empty from '../ui/Empty.svelte'

  const clients = $derived(live.data.clients.filter(online))
  const states = $derived(clients.map((c) => syncState(c.health)))
  const overall = $derived(
    (['poor', 'fair', 'good'] as const).find((s) => states.includes(s)) ?? 'unknown',
  )
  const skew = $derived(
    Math.max(0, ...clients.map((c) => Math.abs(c.health?.sync_error_to_group_us ?? 0))),
  )
  const count = (key: 'underrun_count' | 'stale_drop_count') =>
    clients.reduce((sum, c) => sum + (c.health?.[key] ?? 0), 0)

  const COLORS: Record<Sync, string> = {
    good: 'bg-good',
    fair: 'bg-warn',
    poor: 'bg-bad',
    unknown: 'bg-soft/50',
  }
  const ms = (v: number | undefined) => (v === undefined ? '–' : `${v.toFixed(0)} ms`)
  const COLUMNS: [Parameters<typeof t>[0], (h: HealthReport) => string][] = [
    ['sync.skew', (h) => micros(h.sync_error_to_group_us)],
    [
      'sync.playout',
      (h) =>
        [h.playout_error_us_p50, h.playout_error_us_p95, h.playout_error_us_p99]
          .map(micros)
          .join(' / '),
    ],
    ['sync.buffer', (h) => ms(h.buffer_depth_ms)],
    ['sync.jitter', (h) => ms(h.jitter_ms)],
    ['sync.clock', (h) => micros(h.clock_offset_us)],
    ['sync.output', (h) => micros(h.output_latency_us)],
    ['sync.callback', (h) => micros(h.callback_xrun_us_p99)],
    ['sync.underruns', (h) => String(h.underrun_count)],
    ['sync.stale', (h) => String(h.stale_drop_count)],
    [
      'sync.late',
      (h) => `${h.callback_starvation_count ?? 0} / ${h.audio_callback_xrun_count ?? 0}`,
    ],
  ]
</script>

<header>
  <h1>{t('nav.sync')}</h1>
  <p class="hint mt-1">{t('sync.hint')}</p>
</header>

<section class="panel flex flex-wrap items-center gap-x-10 gap-y-4 p-4" role="status">
  <p class="flex items-center gap-3 text-lg font-semibold">
    <span class="size-3 rounded-full {COLORS[overall]}"></span>{t(`sync.${overall}`)}
  </p>
  <dl class="flex flex-wrap gap-x-10 gap-y-3">
    {#each [[t('sync.max_skew'), micros(skew)], [t('sync.underruns'), count('underrun_count')], [t('sync.stale'), count('stale_drop_count')]] as [label, value] (label)}
      <div>
        <dt class="hint">{label}</dt>
        <dd class="num font-medium">{value}</dd>
      </div>
    {/each}
  </dl>
</section>

{#if clients.length}
  <div class="panel overflow-x-auto">
    <table class="table">
      <thead>
        <tr>
          <th class="sticky left-0 z-1 bg-panel">{t('speaker')}</th>
          <th>{t('sync.dsp')}</th>
          {#each COLUMNS as [key] (key)}<th class="text-right!">{t(key)}</th>{/each}
        </tr>
      </thead>
      <tbody>
        {#each clients as c, i (c.id)}
          <tr>
            <td class="sticky left-0 z-1 bg-panel">
              <span class="flex items-center gap-2 font-medium whitespace-nowrap">
                <span
                  class="size-2 rounded-full {COLORS[states[i]!]}"
                  role="img"
                  aria-label={t(`sync.${states[i]!}`)}
                ></span>
                {clientName(c)}
              </span>
            </td>
            <td class="num whitespace-nowrap">
              {c.dsp.report?.active ? micros(c.dsp.report.latency_us) : '–'}
            </td>
            {#each COLUMNS as [key, value] (key)}
              <td class="num text-right whitespace-nowrap">{c.health ? value(c.health) : '–'}</td>
            {/each}
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
  <p class="hint">{t('sync.legend')}</p>
{:else}
  <div class="panel"><Empty text={t('speakers.empty')} /></div>
{/if}
