<script lang="ts">
  import { Copy, FileInput, Plus, Save, Trash2, Undo2 } from '@lucide/svelte'
  import { onDestroy } from 'svelte'
  import { api, ApiError, type DspPreset, type DspSettings, type EqKind } from '../lib/api'
  import { hasGain } from '../lib/eq'
  import { clientName, micros } from '../lib/format'
  import { t, type Key } from '../lib/i18n.svelte'
  import { live } from '../lib/live.svelte'
  import { online } from '../lib/model'
  import { session } from '../lib/session.svelte'
  import { matching, MAX_BANDS, MAX_Q, newBand, withSound } from '../lib/sound'
  import { attempt, errorText, toasts } from '../lib/toast.svelte'
  import { ask } from '../ui/ask.svelte'
  import Check from '../ui/Check.svelte'
  import Dialog from '../ui/Dialog.svelte'
  import EqGraph from '../ui/EqGraph.svelte'
  import Field from '../ui/Field.svelte'
  import Meter from '../ui/Meter.svelte'
  import Slider from '../ui/Slider.svelte'
  import StageSpectrum, { bandColors, frequencyLabel } from '../ui/StageSpectrum.svelte'
  import ImportFilters from './ImportFilters.svelte'

  let { id }: { id: string } = $props()
  const client = $derived(live.data.clients.find((c) => c.id === id))
  const report = $derived(client?.dsp.report)
  const locked = $derived(!session.can('operator'))

  // ----- The sound, which the server gets while somebody changes it
  let draft = $state<{ enabled: boolean; settings: DspSettings } | null>(null)
  const text = () => JSON.stringify(draft)
  /** What the server has, and what it had when the page was opened. */
  let sent = ''
  let opened = $state('')
  const changed = $derived(opened !== '' && JSON.stringify(draft) !== opened)

  async function load() {
    const { enabled, settings } = await api.dsp(id)
    // Somebody may have begun to move something in the meantime.
    if (draft && text() !== sent) return
    const next = JSON.stringify({ enabled, settings })
    if (next === sent) return
    draft = JSON.parse(next)
    sent = next
    opened = next
  }

  let sending = false
  async function push() {
    if (sending) return
    sending = true
    // Moving a slider makes many changes. Only the last one of them counts.
    while (text() !== sent) {
      const now = text()
      const { enabled, settings } = JSON.parse(now)
      try {
        await api.setDsp(id, enabled, settings)
        sent = now
      } catch (e) {
        toasts.show(errorText(e), true)
        // Without an answer it is tried again when the server is back.
        if (e instanceof ApiError && e.status !== 0) {
          draft = JSON.parse(sent)
        }
        break
      }
      await new Promise((r) => setTimeout(r, 80))
    }
    sending = false
  }
  $effect(() => {
    if (live.connected && draft && !locked && text() !== sent) void push()
  })
  // Another window or program may change the sound as well.
  $effect(() => {
    void client?.dsp
    if (!live.connected) return
    const timer = setTimeout(() => !sending && attempt(load), draft ? 500 : 0)
    return () => clearTimeout(timer)
  })
  const undo = () => (draft = JSON.parse(opened))

  // ----- Presets
  let presets = $state.raw<DspPreset[]>([])
  const loadPresets = async () => (presets = await api.dspPresets())
  attempt(loadPresets)
  const preset = $derived(draft ? matching(presets, $state.snapshot(draft.settings)) : undefined)
  const presetName = (p: DspPreset) => (p.builtin ? t(`preset.${p.id}` as Key) : p.name)
  let naming = $state(false)
  let name = $state('')
  /** The own preset that was chosen last, to save it again under the same name. */
  let last = $state('')

  function choose(id: string) {
    const chosen = presets.find((p) => p.id === id)
    if (!chosen || !draft) return
    last = chosen.builtin ? '' : chosen.name
    draft.settings = withSound($state.snapshot(draft.settings), chosen.settings)
    selected = Math.min(selected, draft.settings.eq.bands.length - 1)
  }
  async function savePreset(e: SubmitEvent) {
    e.preventDefault()
    const settings = $state.snapshot(draft!.settings)
    const worked = await attempt(async () => {
      last = (await api.saveDspPreset(name, { ...settings, bypass: false })).name
      await loadPresets()
    }, t('saved'))
    if (worked) naming = false
  }
  async function deletePreset(p: DspPreset) {
    if (!(await ask(t('preset.delete_ask', { name: p.name }), t('delete')))) return
    await attempt(async () => {
      await api.deleteDspPreset(p.id)
      await loadPresets()
    })
  }

  // ----- The same sound for other speakers
  let copying = $state(false)
  let targets = $state<string[]>([])
  const others = $derived(live.data.clients.filter((c) => c.id !== id))
  async function copy(e: SubmitEvent) {
    e.preventDefault()
    const { enabled, settings } = $state.snapshot(draft!)
    const worked = await attempt(async () => {
      for (const to of targets) {
        const theirs = await api.dsp(to)
        await api.setDsp(to, enabled, withSound(theirs.settings, settings))
      }
    }, t('saved'))
    if (worked) copying = false
  }

  // ----- Equalizer
  const KINDS: EqKind[] = [
    'bell',
    'low_shelf',
    'high_shelf',
    'notch',
    'low_pass',
    'high_pass',
    'all_pass',
  ]
  let selected = $state(0)
  let importing = $state(false)
  function addBand(freq = 1000, gain = 0) {
    const bands = draft!.settings.eq.bands
    if (bands.length >= MAX_BANDS) return
    bands.push(newBand('bell', freq, gain))
    selected = bands.length - 1
  }
  function removeBand() {
    draft!.settings.eq.bands.splice(selected, 1)
    selected = Math.max(0, selected - 1)
  }

  const BANDS = ['low', 'lowmid', 'highmid', 'high'] as const
  const crossover = (i: number, side: -1 | 1) => {
    const other = draft!.settings.multiband.crossovers[i + side]
    return other === undefined ? (side < 0 ? 40 : 16_000) : side < 0 ? other * 1.3 : other / 1.3
  }

  // ----- Levels, which the speaker only measures while this page is in sight
  let visible = $state(!document.hidden)
  let analyzer = $state(localStorage.getItem('spectrum') !== 'off')
  const watching = $derived(visible && !!report?.active)
  $effect(() => live.watch(watching ? id : null))
  onDestroy(() => live.watch(null))
  const m = $derived(live.meters ?? undefined)
  const spectrum = $derived(analyzer ? live.spectrum : null)
  const correlation = $derived(spectrum?.correlation)
</script>

<svelte:document onvisibilitychange={() => (visible = !document.hidden)} />

{#if !client}
  <h1>{t('not_found')}</h1>
  <a class="text-accent underline" href="/speakers">{t('nav.speakers')}</a>
{:else if draft}
  {const s = $derived(draft.settings)}
  <header class="flex flex-wrap items-center gap-x-3 gap-y-2">
    <div class="min-w-0 grow">
      <h1 class="truncate">{clientName(client)}</h1>
      <p class="hint mt-1" role="status">
        {#if !client.dsp.supported}
          <span class="text-warn">{t(online(client) ? 'dsp.unsupported' : 'dsp.unknown')}</span>
        {:else if !online(client)}
          {t('dsp.offline')}
        {:else if report?.active}
          {t('dsp.active', {
            latency: micros(report.latency_us),
            rate: Number((report.sample_rate / 1000).toFixed(1)),
          })}
        {:else if client.dsp.enabled && report?.error}
          <span class="text-bad">{t('dsp.error', { error: report.error })}</span>
        {:else}
          {t(client.dsp.enabled ? 'dsp.waiting' : 'dsp.inactive')}
        {/if}
      </p>
    </div>
    {#if !locked}
      <button class="btn" onclick={undo} disabled={!changed}><Undo2 size={18} />{t('undo')}</button>
    {/if}
    <Check label={t('dsp.switch')} bind:checked={draft.enabled} disabled={locked} />
  </header>

  <div class="flex flex-wrap items-end gap-3">
    <Field label={t('preset')} class="grow sm:max-w-xs">
      <select
        class="input"
        disabled={locked}
        value={preset?.id ?? ''}
        onchange={(e) => choose(e.currentTarget.value)}
      >
        {#if !preset}<option value="" disabled>{t('sound.custom')}</option>{/if}
        {#each presets as p (p.id)}<option value={p.id}>{presetName(p)}</option>{/each}
      </select>
    </Field>
    {#if !locked}
      <button class="btn" disabled={!!preset} onclick={() => ((name = last), (naming = true))}>
        <Save size={18} />{t('preset.save')}
      </button>
      {#if preset && !preset.builtin}
        <button
          class="icon-btn"
          onclick={() => deletePreset(preset)}
          aria-label={t('preset.delete')}
          title={t('preset.delete')}
        >
          <Trash2 size={18} />
        </button>
      {/if}
      {#if others.length}
        <button class="btn" onclick={() => ((targets = []), (copying = true))}>
          <Copy size={18} />{t('sound.copy')}
        </button>
      {/if}
      <div class="ml-auto"><Check label={t('sound.bypass')} bind:checked={s.bypass} /></div>
    {/if}
  </div>

  <section
    class="panel grid gap-x-6 gap-y-3 p-4 sm:grid-cols-2 lg:grid-cols-3"
    aria-label={t('sound.meters')}
  >
    <Meter label={t('sound.input')} value={m?.input_peak_db} min={-60} max={0} unit="dBFS" />
    <Meter label={t('sound.momentary')} value={m?.momentary_lufs} min={-50} max={0} unit="LUFS" />
    <Meter label={t('sound.short')} value={m?.short_term_lufs} min={-50} max={0} unit="LUFS" />
    <Meter label={t('sound.agc_gain')} value={m?.agc_gain_db} min={-15} max={15} from={0} />
    <Meter
      label={t('sound.limiter_reduction')}
      value={m ? -Math.abs(m.limiter_reduction_db) : undefined}
      min={-12}
      max={0}
      from={0}
    />
    <Meter
      label={t('sound.output')}
      value={m?.output_peak_db}
      min={-60}
      max={0}
      unit="dBFS"
      hot={-0.1}
    />
  </section>

  <fieldset disabled={locked} class="contents">
    <section class="panel grid gap-4 p-4 {s.bypass ? 'opacity-60' : ''}">
      <div class="flex flex-wrap items-center justify-between gap-x-6 gap-y-1">
        <h2 class="grow">{t('sound.eq')}</h2>
        <Check
          label={t('sound.analyzer')}
          bind:checked={analyzer}
          onchange={() => localStorage.setItem('spectrum', analyzer ? 'on' : 'off')}
        />
        <Check label={t('enabled')} bind:checked={s.eq.enabled} />
      </div>
      <EqGraph
        eq={s.eq}
        highPass={s.high_pass}
        bind:selected
        disabled={locked}
        onadd={addBand}
        {spectrum}
        change={m?.eq_change_db}
        rate={report?.sample_rate || undefined}
        maxQ={MAX_Q}
      />
      <div class="flex flex-wrap items-center gap-2">
        <button class="btn" onclick={() => addBand()} disabled={s.eq.bands.length >= MAX_BANDS}>
          <Plus size={18} />{t('sound.add_band')}
        </button>
        <button class="btn" onclick={removeBand} disabled={!s.eq.bands[selected]}>
          <Trash2 size={18} />{t('sound.remove_band')}
        </button>
        <button class="btn" onclick={() => (importing = true)}>
          <FileInput size={18} />{t('import')}
        </button>
        <span class="num hint ml-auto">
          {t('sound.bands', { n: s.eq.bands.length, max: MAX_BANDS })}
        </span>
      </div>
      {#if s.eq.bands[selected]}
        {const b = $derived(s.eq.bands[selected]!)}
        <div class="grid items-end gap-x-6 gap-y-3 sm:grid-cols-2 lg:grid-cols-5">
          <Check label="{t('sound.band')} {selected + 1}" bind:checked={b.enabled} />
          <Field label={t('sound.shape')}>
            <select class="input" bind:value={b.kind}>
              {#each KINDS as k (k)}
                <option value={k}>{t(`eq.${k}`)}</option>
              {/each}
            </select>
          </Field>
          <Slider
            label={t('sound.freq')}
            bind:value={b.freq}
            min={20}
            max={20000}
            step={0.1}
            unit="Hz"
            log
          />
          <Slider
            label={t('sound.gain')}
            bind:value={b.gain_db}
            min={-24}
            max={24}
            step={0.1}
            unit="dB"
            disabled={!hasGain(b.kind)}
          />
          <Slider label={t('sound.q')} bind:value={b.q} min={0.1} max={MAX_Q} step={0.01} log />
        </div>
        <div class="grid gap-3 rounded-lg border border-line p-4">
          <Check
            label={t('sound.dynamic')}
            hint={t('sound.dynamic_hint')}
            bind:checked={b.dynamic.enabled}
            disabled={!hasGain(b.kind)}
          />
          {#if b.dynamic.enabled && hasGain(b.kind)}
            <div class="grid gap-x-6 gap-y-3 sm:grid-cols-2 lg:grid-cols-4">
              <Slider
                label={t('sound.range')}
                bind:value={b.dynamic.range_db}
                min={-24}
                max={24}
                step={0.5}
                unit="dB"
              />
              <Slider
                label={t('sound.threshold')}
                bind:value={b.dynamic.threshold_db}
                min={-80}
                max={0}
                step={0.5}
                unit="dB"
              />
              <Slider
                label={t('sound.attack')}
                bind:value={b.dynamic.attack_ms}
                min={0.5}
                max={500}
                step={0.5}
                unit="ms"
                log
              />
              <Slider
                label={t('sound.release')}
                bind:value={b.dynamic.release_ms}
                min={10}
                max={3000}
                step={1}
                unit="ms"
                log
              />
            </div>
            <div class="grid gap-x-6 gap-y-3 sm:grid-cols-2">
              <Meter
                label={t('sound.level')}
                value={m?.eq_level_db[selected]}
                min={-80}
                max={0}
                mark={b.dynamic.threshold_db}
              />
              <Meter
                label={t('sound.change')}
                value={m?.eq_change_db[selected]}
                min={-24}
                max={24}
                from={0}
              />
            </div>
          {/if}
        </div>
      {/if}
      <p class="hint">{t('sound.eq_hint')}</p>
      <div class="grid items-end gap-x-6 gap-y-4 border-t border-line pt-4 sm:grid-cols-2">
        <Check
          label={t('sound.high_pass')}
          hint={t('sound.high_pass_hint')}
          bind:checked={s.high_pass.enabled}
        />
        <Slider
          label={t('sound.freq')}
          bind:value={s.high_pass.freq}
          min={10}
          max={500}
          step={1}
          unit="Hz"
          log
          disabled={!s.high_pass.enabled}
        />
        <Check
          label={t('sound.preamp_auto')}
          hint={t('sound.preamp_hint')}
          bind:checked={s.preamp.auto}
        />
        <Slider
          label={t('sound.preamp')}
          bind:value={s.preamp.gain_db}
          min={-24}
          max={12}
          step={0.5}
          unit="dB"
          disabled={s.preamp.auto}
        />
      </div>
    </section>

    <div class="grid gap-5 xl:grid-cols-2">
      <section class="processor panel" style="--tone:#46e2be">
        <div class="processor-head">
          <h2>{t('sound.agc')}</h2>
          <Check label={t('enabled')} bind:checked={s.agc.enabled} />
        </div>
        {#if analyzer}
          <StageSpectrum stage="agc" {spectrum} bypass={s.bypass || !s.agc.enabled} />
        {/if}
        <Meter
          label={t('sound.agc_gain')}
          value={m?.agc_gain_db}
          min={-24}
          max={24}
          from={0}
          mark={0}
        />
        <div class="grid gap-x-5 gap-y-2 sm:grid-cols-2">
          <div class="sm:col-span-2">
            <Slider
              label={t('sound.target')}
              bind:value={s.agc.target_lufs}
              min={-40}
              max={-8}
              step={0.5}
              unit="LUFS"
            />
          </div>
          <Slider
            label={t('sound.boost')}
            bind:value={s.agc.max_boost_db}
            min={0}
            max={24}
            step={0.5}
            unit="dB"
          />
          <Slider
            label={t('sound.cut')}
            bind:value={s.agc.max_cut_db}
            min={0}
            max={24}
            step={0.5}
            unit="dB"
          />
          <Slider
            label={t('sound.speed')}
            bind:value={s.agc.speed_db_per_sec}
            min={0.1}
            max={12}
            step={0.1}
            unit="dB/s"
            log
          />
          <Slider
            label={t('sound.gate')}
            bind:value={s.agc.gate_lufs}
            min={-70}
            max={-20}
            step={1}
            unit="LUFS"
          />
        </div>
        <p class="hint">{t('sound.agc_hint')}</p>
      </section>
      <section class="processor panel" style="--tone:#ff9569">
        <div class="processor-head">
          <h2>{t('sound.limiter')}</h2>
          <Check label={t('enabled')} bind:checked={s.limiter.enabled} />
        </div>
        {#if analyzer}
          <StageSpectrum stage="limiter" {spectrum} bypass={!s.limiter.enabled} />
        {/if}
        <Meter
          label={t('sound.reduction')}
          value={m ? -Math.abs(m.limiter_reduction_db) : undefined}
          min={-18}
          max={0}
          from={0}
        />
        {#if !s.limiter.enabled}
          <p class="text-sm text-warn" role="status">{t('sound.unprotected')}</p>
        {/if}
        <div class="grid gap-2">
          <Slider
            label={t('sound.drive')}
            bind:value={s.limiter.drive_db}
            min={-12}
            max={18}
            step={0.5}
            unit="dB"
            disabled={!s.limiter.enabled}
          />
          <Slider
            label={t('sound.ceiling')}
            bind:value={s.limiter.ceiling_dbtp}
            min={-12}
            max={-0.1}
            step={0.1}
            unit="dBTP"
            disabled={!s.limiter.enabled}
          />
          <Slider
            label={t('sound.release')}
            bind:value={s.limiter.release_ms}
            min={10}
            max={2000}
            step={1}
            unit="ms"
            log
            disabled={!s.limiter.enabled}
          />
        </div>
        <Meter
          label={t('sound.output')}
          value={m?.output_peak_db}
          min={-60}
          max={0}
          unit="dBFS"
          hot={-0.1}
        />
      </section>
    </div>

    <section class="processor panel" style="--tone:#80c5ff">
      <div class="processor-head">
        <h2>{t('sound.stereo')}</h2>
        <Check label={t('enabled')} bind:checked={s.stereo.enabled} />
      </div>
      <div class="grid items-center gap-5 {analyzer ? 'lg:grid-cols-[1.5fr_1fr]' : ''}">
        {#if analyzer}
          <StageSpectrum
            stage="stereo"
            {spectrum}
            mono={s.stereo.enabled && !s.bypass ? s.stereo.mono_below_hz : 0}
            bypass={s.bypass || !s.stereo.enabled}
          />
        {/if}
        <div class="grid gap-3">
          {#if analyzer}
            <div>
              <div class="flex items-center justify-between gap-2 text-sm">
                <span class="text-soft">{t('sound.correlation')}</span>
                <span class={['num', { 'text-bad': correlation != null && correlation < 0 }]}>
                  {correlation == null
                    ? '–'
                    : (correlation > 0 ? '+' : '') + correlation.toFixed(2)}
                </span>
              </div>
              <div class="phase-track">
                {#if correlation != null}
                  <span style:left="{(correlation + 1) * 50}%"></span>
                {/if}
              </div>
              <div class="num flex justify-between text-xs text-soft">
                <span>−1</span><span>0</span><span>+1</span>
              </div>
            </div>
          {/if}
          <Slider
            label={t('sound.width')}
            bind:value={s.stereo.width}
            min={0}
            max={2}
            step={0.05}
          />
          <Slider
            label={t('sound.mono')}
            bind:value={s.stereo.mono_below_hz}
            min={0}
            max={500}
            step={5}
            unit="Hz"
          />
        </div>
      </div>
    </section>

    <section class="processor panel">
      <div class="processor-head">
        <h2>{t('sound.multiband')}</h2>
        <Check label={t('enabled')} bind:checked={s.multiband.enabled} />
      </div>
      {#if analyzer}
        <StageSpectrum
          stage="multiband"
          {spectrum}
          crossovers={s.multiband.crossovers}
          bypass={s.bypass || !s.multiband.enabled}
        />
      {/if}
      <div class="grid gap-3 sm:grid-cols-2 xl:grid-cols-4">
        {#each s.multiband.bands as b, i (i)}
          <div class="band grid min-w-0 content-start gap-2" style:--tone={bandColors[i]}>
            <div class="flex flex-wrap items-center justify-between gap-1">
              <h3>{t(`sound.${BANDS[i]!}`)}</h3>
              <span class="num text-xs text-soft">
                {frequencyLabel(s.multiband.crossovers[i - 1] ?? 20)}–{frequencyLabel(
                  s.multiband.crossovers[i] ?? 20000,
                )} Hz
              </span>
            </div>
            <Meter
              label={t('sound.reduction')}
              value={m && s.multiband.enabled && !s.bypass
                ? -Math.abs(m.band_reduction_db[i] ?? 0)
                : undefined}
              min={-18}
              max={0}
              from={0}
            />
            <Slider
              label={t('sound.threshold')}
              bind:value={b.threshold_db}
              min={-60}
              max={0}
              step={0.5}
              unit="dB"
            />
            <Slider
              label={t('sound.ratio')}
              bind:value={b.ratio}
              min={1}
              max={20}
              step={0.1}
              unit=": 1"
              log
            />
            <Slider
              label={t('sound.attack')}
              bind:value={b.attack_ms}
              min={0.5}
              max={500}
              step={0.5}
              unit="ms"
              log
            />
            <Slider
              label={t('sound.release')}
              bind:value={b.release_ms}
              min={10}
              max={3000}
              step={1}
              unit="ms"
              log
            />
            <Slider
              label={t('sound.makeup')}
              bind:value={b.makeup_db}
              min={-12}
              max={18}
              step={0.5}
              unit="dB"
            />
            {#if i < 3}
              <Slider
                label={t('sound.crossover')}
                bind:value={s.multiband.crossovers[i]!}
                min={Math.round(crossover(i, -1))}
                max={Math.round(crossover(i, 1))}
                step={1}
                unit="Hz"
                log
              />
            {/if}
          </div>
        {/each}
      </div>
    </section>

    <section class="processor panel" style="--tone:#ffd166">
      <div class="processor-head"><h2>{t('speaker.section')}</h2></div>
      <p class="hint">{t('speaker.section_hint')}</p>
      <div class="grid gap-4 lg:grid-cols-3">
        <div class="grid content-start gap-3">
          <Field label={t('speaker.channels')}>
            <select class="input" bind:value={s.speaker.channel_mode}>
              {#each ['stereo', 'mono', 'left', 'right', 'swap'] as const as mode (mode)}
                <option value={mode}>{t(`speaker.${mode}`)}</option>
              {/each}
            </select>
          </Field>
          {#each ['high_pass', 'low_pass'] as const as side (side)}
            {const x = $derived(s.speaker.crossover[side])}
            <div class="grid gap-2 border-t border-line pt-3">
              <Check
                label={t(`speaker.${side}`)}
                hint={t(`speaker.${side}_hint`)}
                bind:checked={x.enabled}
              />
              {#if x.enabled}
                <Slider
                  label={t('sound.freq')}
                  bind:value={x.freq}
                  min={20}
                  max={20000}
                  step={1}
                  unit="Hz"
                  log
                />
                <Field label={t('speaker.slope')}>
                  <select class="input" bind:value={x.slope_db_per_oct}>
                    {#each [12, 24, 48] as slope (slope)}
                      <option value={slope}>{slope} dB/oct</option>
                    {/each}
                  </select>
                </Field>
              {/if}
            </div>
          {/each}
        </div>
        {#each ['left', 'right'] as const as side, i (side)}
          {const out = $derived(s.speaker.channels[i]!)}
          <div class="band grid min-w-0 content-start gap-2">
            <h3>{t(`speaker.out_${side}`)}</h3>
            <Slider
              label={t('speaker.trim')}
              bind:value={out.trim_db}
              min={-24}
              max={12}
              step={0.1}
              unit="dB"
            />
            <Slider
              label={t('speaker.delay')}
              bind:value={out.delay_ms}
              min={0}
              max={50}
              step={0.05}
              unit="ms"
            />
            <p class="num hint">
              {t('speaker.distance', { m: (out.delay_ms * 0.343).toFixed(2) })}
            </p>
            <Check label={t('speaker.invert')} bind:checked={out.invert} />
            <Check label={t('mute')} bind:checked={out.mute} />
          </div>
        {/each}
      </div>
    </section>
  </fieldset>
{/if}

{#if naming}
  <Dialog title={t('preset.save')} onclose={() => (naming = false)}>
    <form class="grid gap-4" onsubmit={savePreset}>
      <Field label={t('name')} hint={t('preset.save_hint')}>
        <input class="input" bind:value={name} required maxlength="60" />
      </Field>
      <button class="btn btn-primary justify-self-end">{t('save')}</button>
    </form>
  </Dialog>
{/if}

{#if copying}
  <Dialog title={t('sound.copy')} onclose={() => (copying = false)}>
    <form class="grid gap-3" onsubmit={copy}>
      <p class="hint">{t('sound.copy_hint')}</p>
      {#each others as c (c.id)}
        <label class="flex min-h-9 items-center gap-3">
          <input type="checkbox" bind:group={targets} value={c.id} />
          {clientName(c)}
          {#if online(c) && !c.dsp.supported}
            <span class="hint">{t('dsp.unsupported_short')}</span>
          {/if}
        </label>
      {/each}
      <button class="btn btn-primary justify-self-end" disabled={!targets.length}>
        {t('sound.copy_do')}
      </button>
    </form>
  </Dialog>
{/if}

{#if importing && draft}
  <ImportFilters
    onclose={() => (importing = false)}
    ontake={(bands, preamp) => {
      draft!.settings.eq = { enabled: true, bands }
      if (preamp !== undefined) draft!.settings.preamp = { auto: false, gain_db: preamp }
      selected = 0
      importing = false
    }}
  />
{/if}

<style>
  .processor {
    --tone: #cea4ff;
    display: grid;
    min-width: 0;
    gap: 1rem;
    padding: 1rem;
    align-content: start;
  }
  .processor-head {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    gap: 0.5rem;
    align-items: center;
    min-height: 2.5rem;
  }
  .processor-head h2,
  .band h3 {
    display: flex;
    align-items: center;
    gap: 9px;
  }
  .processor-head h2::before,
  .band h3::before {
    content: '';
    width: 4px;
    height: 1em;
    background: var(--signal);
    border-radius: 4px;
  }
  .processor,
  .band {
    --signal: color-mix(in srgb, var(--tone) 75%, var(--ink));
    --slider-color: var(--signal);
  }
  .band {
    border: 1px solid var(--line);
    border-top: 2px solid var(--signal);
    border-radius: 10px;
    padding: 12px;
    background: linear-gradient(color-mix(in srgb, var(--tone) 5%, transparent), transparent 42%);
  }
  .processor :global(.bg-accent) {
    background: var(--signal);
  }
  .phase-track {
    position: relative;
    margin: 9px 3px 6px;
    height: 5px;
    background: linear-gradient(90deg, var(--bad), var(--line) 50%, var(--good));
    border-radius: 4px;
  }
  .phase-track span {
    position: absolute;
    top: 50%;
    width: 5px;
    height: 15px;
    transform: translate(-50%, -50%);
    background: var(--ink);
    box-shadow: 0 0 0 1px var(--panel);
    border-radius: 3px;
    transition: left 80ms linear;
  }
</style>
