<script lang="ts">
  import { api } from '../lib/api'
  import { readTuning, saveTuning, type Tuning } from '../lib/config'
  import { t } from '../lib/i18n.svelte'
  import { restart } from '../lib/restart.svelte'
  import { attempt } from '../lib/toast.svelte'
  import Check from '../ui/Check.svelte'
  import Field from '../ui/Field.svelte'

  let d = $state<Tuning | null>(null)
  let busy = $state(false)
  attempt(async () => (d = readTuning(await api.configText())))

  const auto = (min_ms: number, max_ms: number, up: number, down: number, cooldown_ms: number) => ({
    enabled: true,
    min_ms,
    max_ms,
    step_up_ms: up,
    step_down_ms: down,
    cooldown_ms,
  })
  const audio = (buffer_ms: number, output_prefill_ms: number) => ({
    buffer_ms,
    chunk_ms: 20,
    output_prefill_ms,
  })
  const tcp = { mode: 'tcp', udp_port: 0 } as const
  const PROFILES = [
    ['stable', { audio: audio(1200, 0), transport: tcp }],
    ['balanced', { audio: audio(800, 280), transport: tcp }],
    [
      'wifi',
      { audio: audio(900, 300), auto_buffer: auto(800, 1400, 160, 40, 6000), transport: tcp },
    ],
    [
      'arq',
      {
        audio: audio(800, 200),
        auto_buffer: auto(800, 2000, 150, 40, 4000),
        transport: { mode: 'rist', udp_port: 1712 },
      },
    ],
    [
      'rtp',
      {
        audio: audio(1200, 300),
        auto_buffer: auto(1200, 2400, 200, 50, 4000),
        transport: { mode: 'rtp_udp', udp_port: 1712 },
      },
    ],
  ] as const
  function use(profile: Partial<Tuning>) {
    d = structuredClone({
      auto_buffer: { ...$state.snapshot(d!.auto_buffer), enabled: false },
      ...profile,
    } as Tuning)
  }

  async function save(e: SubmitEvent) {
    e.preventDefault()
    busy = true
    const wanted = $state.snapshot(d!)
    const worked = await attempt(
      async () => api.saveConfigRaw(saveTuning(await api.configText(), wanted)),
      t('saved'),
    )
    if (worked) restart.needed = true
    busy = false
  }
</script>

{#snippet number(
  label: Parameters<typeof t>[0],
  get: () => number,
  set: (v: number) => void,
  min: number,
  max: number,
  hint?: Parameters<typeof t>[0],
)}
  <Field label="{t(label)} (ms)" hint={hint && t(hint)}>
    <input class="input num" type="number" {min} {max} required bind:value={get, set} />
  </Field>
{/snippet}

{#if d}
  {const x = $derived(d)}
  <section class="grid gap-3">
    <div>
      <h2>{t('tuning.profiles')}</h2>
      <p class="hint mt-1">{t('tuning.profiles_hint')}</p>
    </div>
    <div class="grid gap-3 sm:grid-cols-2 xl:grid-cols-5">
      {#each PROFILES as [name, profile] (name)}
        <button
          class="panel grid content-start gap-1 p-4 text-left hover:border-accent"
          onclick={() => use(profile as unknown as Partial<Tuning>)}
        >
          <span class="font-medium">{t(`tuning.${name}`)}</span>
          <span class="hint">{t(`tuning.${name}_hint`)}</span>
        </button>
      {/each}
    </div>
  </section>

  <form class="panel grid gap-5 p-4" onsubmit={save}>
    <div class="grid gap-4 sm:grid-cols-3">
      {@render number(
        'tuning.buffer',
        () => x.audio.buffer_ms,
        (v) => (x.audio.buffer_ms = v),
        20,
        10000,
        'tuning.buffer_hint',
      )}
      <Field label="{t('tuning.chunk')} (ms)" hint={t('tuning.chunk_hint')}>
        <select class="input" bind:value={x.audio.chunk_ms}>
          {#each [...new Set( [10, 20, 40, 60, x.audio.chunk_ms] )].toSorted((a, b) => a - b) as ms (ms)}
            <option value={ms}>{ms}</option>
          {/each}
        </select>
      </Field>
      {@render number(
        'tuning.prefill',
        () => x.audio.output_prefill_ms,
        (v) => (x.audio.output_prefill_ms = v),
        0,
        1000,
        'tuning.prefill_hint',
      )}
    </div>
    <div class="grid gap-4 border-t border-line pt-4 sm:grid-cols-3">
      <Field label={t('tuning.transport')} hint={t('tuning.transport_hint')}>
        <select
          class="input"
          bind:value={x.transport.mode}
          onchange={() => (x.transport.udp_port = 0)}
        >
          <option value="tcp">TCP</option>
          <option value="rist">ARQ/UDP</option>
          <option value="rtp_udp">RTP/UDP</option>
          <option value="quic_dgram">QUIC</option>
        </select>
      </Field>
      {#if x.transport.mode === 'rtp_udp' || x.transport.mode === 'rist'}
        <Field label={t('tuning.port')} hint={t('tuning.port_hint')}>
          <input
            class="input num"
            type="number"
            min="0"
            max="65535"
            required
            bind:value={x.transport.udp_port}
          />
        </Field>
      {/if}
    </div>
    <div class="grid gap-4 border-t border-line pt-4">
      <Check
        label={t('tuning.auto')}
        hint={t('tuning.auto_hint')}
        bind:checked={x.auto_buffer.enabled}
      />
      {#if x.auto_buffer.enabled}
        <div class="grid gap-4 sm:grid-cols-3 lg:grid-cols-5">
          {@render number(
            'tuning.min',
            () => x.auto_buffer.min_ms,
            (v) => (x.auto_buffer.min_ms = v),
            20,
            10000,
          )}
          {@render number(
            'tuning.max',
            () => x.auto_buffer.max_ms,
            (v) => (x.auto_buffer.max_ms = v),
            20,
            10000,
          )}
          {@render number(
            'tuning.up',
            () => x.auto_buffer.step_up_ms,
            (v) => (x.auto_buffer.step_up_ms = v),
            1,
            1000,
          )}
          {@render number(
            'tuning.down',
            () => x.auto_buffer.step_down_ms,
            (v) => (x.auto_buffer.step_down_ms = v),
            1,
            1000,
          )}
          {@render number(
            'tuning.cooldown',
            () => x.auto_buffer.cooldown_ms,
            (v) => (x.auto_buffer.cooldown_ms = v),
            100,
            600000,
          )}
        </div>
      {/if}
    </div>
    <button class="btn btn-primary justify-self-end" disabled={busy}>{t('save')}</button>
  </form>
{/if}
