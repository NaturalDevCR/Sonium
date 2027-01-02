<script lang="ts">
  import { Plus, Trash2 } from '@lucide/svelte'
  import { untrack } from 'svelte'
  import { api, type Stream } from '../lib/api'
  import { fromSource, hasGain, toSource, type Band } from '../lib/eq'
  import { t } from '../lib/i18n.svelte'
  import { attempt } from '../lib/toast.svelte'
  import Check from '../ui/Check.svelte'
  import EqGraph from '../ui/EqGraph.svelte'
  import Field from '../ui/Field.svelte'
  import Slider from '../ui/Slider.svelte'

  /** The equalizer that every listener of a source shares. */
  let { stream }: { stream: Stream } = $props()
  const MAX = 10
  const KINDS = ['bell', 'low_shelf', 'high_shelf', 'notch', 'low_pass', 'high_pass'] as const

  const read = () => ({
    enabled: stream.eq_enabled ?? false,
    bands: (stream.eq_bands ?? []).map(fromSource),
  })
  let eq = $state<{ enabled: boolean; bands: Band[] }>(untrack(read))
  let selected = $state(0)
  const text = (x: typeof eq) => JSON.stringify([x.enabled, x.bands.map(toSource)])
  let sent = untrack(() => text(eq))

  let timer: ReturnType<typeof setTimeout> | undefined
  $effect(() => {
    if (text(eq) === sent) return
    timer ??= setTimeout(async () => {
      timer = undefined
      sent = text(eq)
      await attempt(() => api.setEq(stream.id, eq.bands.map(toSource), eq.enabled))
    }, 120)
  })
  // Somebody else may change it as well.
  $effect(() => {
    const theirs = read()
    untrack(() => {
      if (timer || text(eq) !== sent || text(theirs) === sent) return
      eq = theirs
      sent = text(theirs)
    })
  })

  function add(freq = 1000, gain = 0) {
    if (eq.bands.length >= MAX) return
    eq.bands.push(
      fromSource({ filter_type: 'peaking', freq_hz: freq, gain_db: gain, q: 1, enabled: true }),
    )
    selected = eq.bands.length - 1
  }
  function remove() {
    eq.bands.splice(selected, 1)
    selected = Math.max(0, selected - 1)
  }
</script>

<div class="grid gap-3 border-t border-line pt-3">
  <div class="flex flex-wrap items-center gap-2">
    <p class="hint grow">{t('source.eq_hint')}</p>
    <Check label={t('enabled')} bind:checked={eq.enabled} />
  </div>
  <EqGraph {eq} bind:selected disabled={false} onadd={add} maxQ={10} />
  <div class="flex flex-wrap gap-2">
    <button class="btn" onclick={() => add()} disabled={eq.bands.length >= MAX}>
      <Plus size={18} />{t('sound.add_band')}
    </button>
    <button class="btn" onclick={remove} disabled={!eq.bands[selected]}>
      <Trash2 size={18} />{t('sound.remove_band')}
    </button>
  </div>
  {#if eq.bands[selected]}
    {const b = $derived(eq.bands[selected]!)}
    <div class="grid items-end gap-x-6 gap-y-3 sm:grid-cols-2 lg:grid-cols-5">
      <Check label="{t('sound.band')} {selected + 1}" bind:checked={b.enabled} />
      <Field label={t('sound.shape')}>
        <select class="input" bind:value={b.kind}>
          {#each KINDS as k (k)}<option value={k}>{t(`eq.${k}`)}</option>{/each}
        </select>
      </Field>
      <Slider
        label={t('sound.freq')}
        bind:value={b.freq}
        min={20}
        max={20000}
        step={1}
        unit="Hz"
        log
      />
      {#if hasGain(b.kind) || b.kind === 'notch'}
        <Slider
          label={t('sound.gain')}
          bind:value={b.gain_db}
          min={-24}
          max={24}
          step={0.1}
          unit="dB"
          disabled={b.kind === 'notch'}
        />
      {:else}
        <Field label={t('speaker.slope')}>
          <select class="input" bind:value={b.sections}>
            {#each [1, 2, 3, 4] as n (n)}<option value={n}>{n * 12} dB/oct</option>{/each}
          </select>
        </Field>
      {/if}
      <Slider label={t('sound.q')} bind:value={b.q} min={0.1} max={10} step={0.01} log />
    </div>
  {/if}
</div>
