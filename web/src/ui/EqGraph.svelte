<script lang="ts">
  import type { Spectrum } from '../lib/api'
  import { onDestroy } from 'svelte'
  import { bandResponse, hasGain, place, type Band } from '../lib/eq'
  import { t } from '../lib/i18n.svelte'

  let {
    eq,
    highPass,
    selected = $bindable(),
    disabled,
    onadd,
    spectrum = null,
    change,
    rate = 48_000,
    maxQ = 30,
  }: {
    eq: { enabled: boolean; bands: Band[] }
    highPass?: { enabled: boolean; freq: number }
    selected: number
    disabled: boolean
    /** Somebody double-clicked where there is no band. */
    onadd?: (freq: number, gain: number) => void
    spectrum?: Spectrum | null
    /** What the dynamics add to the gain of every band. */
    change?: number[]
    rate?: number
    maxQ?: number
  } = $props()

  const W = 1000
  const H = 320
  const RANGE = 24
  const MIN = 20
  const MAX = 20_000
  const x = (hz: number) => place(hz) * W
  const y = (db: number) => H / 2 - (db / RANGE) * (H / 2)
  const hz = (px: number) => MIN * Math.pow(MAX / MIN, px / W)
  const clamp = (v: number, a: number, b: number) => Math.min(b, Math.max(a, v))

  const response = (b: Band) => bandResponse(b, rate)
  const points = Array.from({ length: 201 }, (_, i) => hz((i / 200) * W))
  const path = (f: (hz: number) => number) =>
    points
      .map((p, i) => `${i ? 'L' : 'M'}${x(p).toFixed(1)} ${y(clamp(f(p), -40, 40)).toFixed(1)}`)
      .join('')
  // Compute coefficients once per band, outside the graph's sampling loop.
  const sum = (bands: Band[]) => {
    const curves = eq.enabled ? bands.map(response) : []
    const cutoff = highPass?.enabled ? highPass.freq : 0
    return (p: number) => {
      // Two cascaded biquads form the engine's fourth-order Butterworth filter.
      const cut = cutoff ? -10 * Math.log10(1 + Math.pow(cutoff / p, 8)) : 0
      return curves.reduce((db, curve) => db + curve(p), cut)
    }
  }
  const total = $derived(path(sum(eq.bands)))
  const moves = (b: Band | undefined): b is Band & { dynamic: NonNullable<Band['dynamic']> } =>
    !!b?.enabled && !!b.dynamic?.enabled && hasGain(b.kind)
  const moved = (b: Band, db: number) => ({ ...b, gain_db: b.gain_db + db })

  // ----- What happens at the moment, drawn smoothly between the messages of the server
  let now = $state.raw<number[]>([])
  const moving = $derived(eq.enabled && eq.bands.some(moves))
  const actual = $derived(
    moving ? path(sum(eq.bands.map((b, i) => (moves(b) ? moved(b, now[i] ?? 0) : b)))) : '',
  )
  /** Everything between the gain and the end of the range. */
  const reach = $derived.by(() => {
    const b = eq.bands[selected]
    if (!moves(b)) return ''
    const end = response(moved(b, b.dynamic.range_db ?? 0))
    const back = [...points].reverse()
    return `${path(response(b))}${back
      .map((p) => `L${x(p).toFixed(1)} ${y(end(p)).toFixed(1)}`)
      .join('')}Z`
  })

  let canvas = $state<HTMLCanvasElement>()
  /** The bottom of the graph. The top is 0 dB. */
  const FLOOR = -84
  const shown: Record<'input' | 'output', number[]> = { input: [], output: [] }
  let last = 0
  let frame = requestAnimationFrame(function draw(at) {
    frame = requestAnimationFrame(draw)
    // Thirty times per second are enough.
    if (at - last < 30) return
    const secs = Math.min(0.2, (at - last) / 1000)
    last = at
    if (moving) {
      const k = 1 - Math.exp(-secs / 0.05)
      now = eq.bands.map((_, i) => (now[i] ?? 0) + k * ((change?.[i] ?? 0) - (now[i] ?? 0)))
    }
    const g = canvas?.getContext('2d')
    if (!canvas || !g) return
    const scale = devicePixelRatio || 1
    const [w, h] = [canvas.clientWidth * scale, canvas.clientHeight * scale]
    if (canvas.width !== Math.round(w) || canvas.height !== Math.round(h))
      [canvas.width, canvas.height] = [w, h]
    g.clearRect(0, 0, w, h)
    if (!spectrum) return
    const style = getComputedStyle(canvas)
    for (const name of ['output', 'input'] as const) {
      // Rises quickly and falls slowly, so that the eye can follow.
      const levels = spectrum[name].map((db, i) => {
        const old = shown[name][i] ?? FLOOR
        return old + (1 - Math.exp(-secs / (db > old ? 0.03 : 0.25))) * (db - old)
      })
      shown[name] = levels
      g.beginPath()
      levels.forEach((db, i) =>
        g.lineTo((i / (levels.length - 1)) * w, Math.min(1.01, db / FLOOR) * h),
      )
      if (name === 'output') {
        g.lineTo(w, h * 1.01)
        g.lineTo(0, h * 1.01)
        g.fillStyle = style.getPropertyValue('--ink')
        g.globalAlpha = 0.13
        g.fill()
      } else {
        g.strokeStyle = style.getPropertyValue('--soft')
        g.lineWidth = scale
        g.globalAlpha = 0.7
        g.stroke()
      }
      g.globalAlpha = 1
    }
  })
  onDestroy(() => cancelAnimationFrame(frame))
  const band = $derived(eq.bands[selected] ? path(response(eq.bands[selected]!)) : '')

  let svg = $state<SVGSVGElement>()
  // Accumulate unrounded deltas. Grabbing the edge of a handle must not recenter it.
  let dragState: {
    pointer: number
    index: number
    range: boolean
    lastX: number
    lastY: number
    x: number
    db: number
    width: number
    height: number
  } | null = null
  let pending = 0
  onDestroy(() => cancelAnimationFrame(pending))
  let width = $state(W)
  let height = $state(H)
  // Circles stay round although the drawing is stretched.
  const squeeze = $derived(`scale(${W / width} ${H / height})`)

  function set(b: Band, freq: number, gain: number) {
    // At the bass end, a whole Hz can span several pixels.
    const resolution = freq < 200 ? 10 : 1
    const f = Math.round(clamp(freq, MIN, MAX) * resolution) / resolution
    const db = !hasGain(b.kind) ? b.gain_db : Math.round(clamp(gain, -RANGE, RANGE) * 10) / 10
    if (b.freq === f && b.gain_db === db) return
    b.freq = f
    b.gain_db = db
  }
  function start(e: PointerEvent, index: number, range = false) {
    if (!svg || dragState || !e.isPrimary || e.button !== 0) return
    selected = index
    if (disabled) return
    const b = eq.bands[index]!
    dragState = {
      pointer: e.pointerId,
      index,
      range,
      lastX: e.clientX,
      lastY: e.clientY,
      x: x(b.freq),
      db: range ? (b.dynamic?.range_db ?? 0) : b.gain_db,
      width: svg.clientWidth,
      height: svg.clientHeight,
    }
    const handle = e.currentTarget as SVGGElement
    handle.setPointerCapture(e.pointerId)
  }
  function paint() {
    pending = 0
    const d = dragState
    if (!d || disabled) return
    const b = eq.bands[d.index]!
    if (d.range) stretch(b, d.db)
    else set(b, hz(d.x), d.db)
  }
  function drag(e: PointerEvent) {
    const d = dragState
    if (!d || e.pointerId !== d.pointer || disabled) return
    const scale = e.shiftKey ? 0.2 : 1
    d.x = clamp(d.x + ((e.clientX - d.lastX) * W * scale) / d.width, 0, W)
    d.db = clamp(d.db - ((e.clientY - d.lastY) * RANGE * 2 * scale) / d.height, -RANGE, RANGE)
    d.lastX = e.clientX
    d.lastY = e.clientY
    if (!pending) pending = requestAnimationFrame(paint)
  }
  function finish(e: PointerEvent) {
    if (dragState?.pointer !== e.pointerId) return
    if (e.type === 'pointerup') drag(e)
    if (pending) {
      cancelAnimationFrame(pending)
      paint()
    }
    dragState = null
  }
  function stretch(b: Band, db: number) {
    if (!b.dynamic) return
    const next = Math.round(clamp(db, -24, 24) * 2) / 2
    if (next === b.dynamic.range_db) return
    b.dynamic.range_db = next
  }

  // Trackpads send small pixel deltas, mice may send lines or whole pages.
  let scrollBand = -1
  let scrollDelta = 0
  let lastWheel = 0
  function wheel(e: WheelEvent, i: number) {
    if (disabled || e.ctrlKey || e.metaKey || (dragState && dragState.index !== i)) return
    const unit = e.deltaMode === 1 ? 32 : e.deltaMode === 2 ? 100 : 1
    const delta = (e.deltaY || (e.shiftKey ? e.deltaX : 0)) * unit
    if (!delta) return
    e.preventDefault()
    selected = i
    const b = eq.bands[i]!
    if (scrollBand !== i || e.timeStamp - lastWheel > 300) scrollDelta = 0
    scrollBand = i
    lastWheel = e.timeStamp
    scrollDelta -= clamp(delta, -100, 100) * (e.shiftKey ? 0.01 : 0.1)
    const steps = Math.trunc(scrollDelta)
    scrollDelta -= steps
    const q = clamp(Math.round(b.q * 100) + steps, 10, maxQ * 100) / 100
    if (q === b.q) return
    b.q = q
  }
  function key(e: KeyboardEvent, i: number) {
    const b = eq.bands[i]!
    const step = e.shiftKey ? 3 : 1
    const moves: Record<string, () => void> = {
      ArrowUp: () => set(b, b.freq, b.gain_db + 0.5 * step),
      ArrowDown: () => set(b, b.freq, b.gain_db - 0.5 * step),
      ArrowRight: () => set(b, b.freq * Math.pow(1.06, step), b.gain_db),
      ArrowLeft: () => set(b, b.freq / Math.pow(1.06, step), b.gain_db),
    }
    if (!moves[e.key] || disabled) return
    e.preventDefault()
    moves[e.key]!()
  }
  const name = (f: number) => (f >= 1000 ? `${f / 1000}k` : `${f}`)
</script>

<div class="relative rounded-md bg-raised" bind:clientWidth={width} bind:clientHeight={height}>
  <canvas bind:this={canvas} class="absolute inset-px size-[calc(100%-2px)]" aria-hidden="true"
  ></canvas>
  <svg
    bind:this={svg}
    viewBox="0 0 {W} {H}"
    preserveAspectRatio="none"
    class="relative block h-64 w-full touch-none select-none rounded-md border border-line sm:h-80 {eq.enabled
      ? ''
      : 'opacity-60'}"
    onpointermove={drag}
    onpointerup={finish}
    onpointercancel={finish}
    onlostpointercapture={finish}
    ondblclick={(e) => {
      if (disabled || !onadd || !svg) return
      const box = svg.getBoundingClientRect()
      const gain = RANGE - ((e.clientY - box.top) / box.height) * 2 * RANGE
      onadd(Math.round(hz(((e.clientX - box.left) / box.width) * W)), Math.round(gain * 2) / 2)
    }}
    role="group"
    aria-label={t('sound.eq')}
  >
    {#each [50, 100, 200, 500, 1000, 2000, 5000, 10000] as f (f)}
      <line
        x1={x(f)}
        x2={x(f)}
        y1="0"
        y2={H}
        class="stroke-line"
        vector-effect="non-scaling-stroke"
      />
    {/each}
    {#each [-18, -12, -6, 0, 6, 12, 18] as db (db)}
      <line
        x1="0"
        x2={W}
        y1={y(db)}
        y2={y(db)}
        class={db ? 'stroke-line' : 'stroke-soft'}
        vector-effect="non-scaling-stroke"
      />
    {/each}
    {#if band}
      <path d="{band}L{W} {H / 2}L0 {H / 2}Z" class="fill-accent" fill-opacity=".14" />
    {/if}
    {#if reach}<path d={reach} class="fill-accent" fill-opacity=".22" />{/if}
    <path
      d={total}
      fill="none"
      class="stroke-accent"
      stroke-width={moving ? 1.25 : 2.5}
      stroke-dasharray={moving ? '5 4' : undefined}
      stroke-linejoin="round"
      vector-effect="non-scaling-stroke"
    />
    {#if moving}
      <path
        d={actual}
        fill="none"
        class="stroke-accent"
        stroke-width="2.5"
        stroke-linejoin="round"
        vector-effect="non-scaling-stroke"
      />
    {/if}
    {const chosen = $derived(eq.bands[selected])}
    {#if moves(chosen)}
      {const range = $derived(chosen.dynamic.range_db ?? 0)}
      <g
        transform="translate({x(chosen.freq)} {y(
          clamp(chosen.gain_db + range, -RANGE, RANGE),
        )}) {squeeze}"
        role="slider"
        tabindex={disabled ? -1 : 0}
        aria-label={t('sound.range')}
        aria-valuenow={range}
        aria-valuemin={-24}
        aria-valuemax={24}
        aria-valuetext="{range} dB"
        aria-disabled={disabled}
        class={disabled ? '' : 'cursor-ns-resize'}
        onkeydown={(e) => {
          const step = { ArrowUp: 0.5, ArrowDown: -0.5 }[e.key]
          if (!step || disabled) return
          e.preventDefault()
          stretch(chosen, range + step * (e.shiftKey ? 3 : 1))
        }}
        onpointerdown={(e) => start(e, selected, true)}
      >
        <circle r="18" fill="transparent" />
        <path d="M0 -9L9 0L0 9L-9 0Z" class="fill-raised stroke-accent" stroke-width="2" />
      </g>
    {/if}
    {#each eq.bands as b, i (i)}
      <g
        transform="translate({x(b.freq)} {y(hasGain(b.kind) ? b.gain_db : 0)}) {squeeze}"
        role="slider"
        tabindex={disabled ? -1 : 0}
        aria-label="{t('sound.band')} {i + 1}"
        aria-valuenow={b.gain_db}
        aria-valuemin={-RANGE}
        aria-valuemax={RANGE}
        aria-valuetext="{b.freq} Hz, {b.gain_db} dB, Q {b.q}"
        aria-disabled={disabled}
        class={disabled ? '' : 'cursor-grab'}
        opacity={b.enabled ? 1 : 0.4}
        onfocus={() => (selected = i)}
        onkeydown={(e) => key(e, i)}
        onpointerdown={(e) => start(e, i)}
        onwheel={(e) => wheel(e, i)}
        ondblclick={(e) => {
          e.stopPropagation()
          if (!disabled) set(b, b.freq, 0)
        }}
      >
        <circle r="22" fill="transparent" />
        <circle
          r="12"
          class={selected === i ? 'fill-accent stroke-raised' : 'fill-raised stroke-accent'}
          stroke-width="2"
        />
        <text
          text-anchor="middle"
          dy="4.5"
          class="text-[13px] font-semibold {selected === i ? 'fill-on-accent' : 'fill-ink'}"
        >
          {i + 1}
        </text>
      </g>
    {/each}
  </svg>
  {#if eq.bands[selected]}
    {const b = $derived(eq.bands[selected]!)}
    <div
      class="num pointer-events-none absolute top-2 left-2 rounded bg-panel/90 px-2 py-1 text-xs text-soft"
      aria-hidden="true"
    >
      <strong class="text-accent">{selected + 1}</strong>
      · {b.freq} Hz
      {#if hasGain(b.kind)}
        · {b.gain_db > 0 ? '+' : ''}{b.gain_db.toFixed(1)} dB{/if}
      · Q {b.q.toFixed(2)}
    </div>
  {/if}
  {#each [50, 100, 200, 500, 1000, 2000, 5000, 10000] as f (f)}
    <span
      class="num pointer-events-none absolute bottom-1 pl-1 text-xs text-soft {f === 200 ||
      f === 2000 ||
      f === 50
        ? 'max-sm:hidden'
        : ''}"
      style:left="{x(f) / 10}%"
    >
      {name(f)}
    </span>
  {/each}
  {#each [-18, -12, -6, 6, 12, 18] as db (db)}
    <span
      class="num pointer-events-none absolute right-1.5 -translate-y-1/2 text-xs text-soft"
      style:top="{(y(db) / H) * 100}%"
    >
      {db > 0 ? '+' : ''}{db}
    </span>
  {/each}
</div>
{#if spectrum}
  <p class="hint flex flex-wrap gap-x-5 gap-y-1">
    <span class="flex items-center gap-2">
      <span class="h-3 w-5 rounded-sm bg-ink/20"></span>{t('sound.after')}
    </span>
    <span class="flex items-center gap-2">
      <span class="w-5 border-t border-soft"></span>{t('sound.before')}
    </span>
  </p>
{/if}
