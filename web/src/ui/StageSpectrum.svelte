<script lang="ts" module>
  export const bandColors = ['#48dfc3', '#68b5ff', '#c198ff', '#ff996a']
  export function frequencyLabel(hz: number) {
    return hz < 1000 ? String(Math.round(hz)) : Number((hz / 1000).toFixed(2)) + 'k'
  }
</script>

<script lang="ts">
  import { onMount } from 'svelte'
  import type { Spectrum } from '../lib/api'
  import { t } from '../lib/i18n.svelte'

  let {
    spectrum,
    stage,
    crossovers,
    mono = 0,
    bypass = false,
  }: {
    spectrum: Spectrum | null
    stage: 'agc' | 'limiter' | 'stereo' | 'multiband'
    crossovers?: readonly number[]
    mono?: number
    bypass?: boolean
  } = $props()

  const taps = {
    agc: ['agc_input', 'input'],
    limiter: ['limiter_input', 'output'],
    stereo: ['side', 'mid'],
    multiband: ['eq_output', 'multiband_output'],
  } as const
  const colors = { agc: '#46e2be', limiter: '#ff9569', stereo: '#80c5ff', multiband: '#cea4ff' }
  const stereo = $derived(stage === 'stereo')
  const first = $derived(stereo ? t('sound.side') : t('sound.input'))
  const second = $derived(stereo ? t('sound.mid') : t('sound.output'))
  const secondary = $derived(stereo ? '#e2a9ff' : '#bcc5d9')
  const available = $derived(Boolean(spectrum?.[taps[stage][0]]?.length))
  let canvas: HTMLCanvasElement
  let visible = $state(false)
  let width = $state(0)
  let cursor = $state<number | null>(null)
  const shown: number[][] = [[], []]
  let last = 0
  const floor = -84

  onMount(() => {
    const observer = new IntersectionObserver(
      ([entry]) => (visible = Boolean(entry?.isIntersecting)),
    )
    observer.observe(canvas)
    return () => observer.disconnect()
  })

  $effect(() => {
    if (!visible || !width) return
    const g = canvas.getContext('2d')
    if (!g) return
    const ratio = devicePixelRatio || 1
    const height = canvas.clientHeight
    if (
      canvas.width !== Math.round(width * ratio) ||
      canvas.height !== Math.round(height * ratio)
    ) {
      canvas.width = Math.round(width * ratio)
      canvas.height = Math.round(height * ratio)
    }
    g.setTransform(ratio, 0, 0, ratio, 0, 0)
    g.clearRect(0, 0, width, height)
    const left = 33,
      right = width - 17,
      top = 12,
      bottom = height - 24
    const x = (hz: number) => left + (Math.log10(hz / 20) / 3) * (right - left)
    const y = (db: number) => top + Math.min(1, Math.max(0, db / floor)) * (bottom - top)
    const line = (x1: number, y1: number, x2: number, y2: number, color: string) => {
      g.strokeStyle = color
      g.beginPath()
      g.moveTo(x1, y1)
      g.lineTo(x2, y2)
      g.stroke()
    }
    g.font = '10px ui-monospace, monospace'
    g.lineWidth = 1
    g.textAlign = 'right'
    g.fillStyle = '#929eb2'
    for (const level of [0, -12, -24, -36, -48, -60, -72, -84]) {
      line(left, y(level), right, y(level), '#ffffff19')
      g.fillText(String(level), left - 7, y(level) + 3)
    }
    g.textAlign = 'center'
    const ticks =
      width < 410
        ? [20, 100, 500, 2000, 20000]
        : [20, 50, 100, 200, 500, 1000, 2000, 5000, 10000, 20000]
    for (const hz of ticks) {
      line(x(hz), top, x(hz), bottom, '#ffffff12')
      g.fillText(frequencyLabel(hz), x(hz), bottom + 16)
    }

    const edges = [20, ...(crossovers ?? []), 20000]
    const color = colors[stage]
    if (crossovers) {
      for (const [i, c] of bandColors.entries()) {
        g.fillStyle = c + '0c'
        g.fillRect(x(edges[i]!), top, x(edges[i + 1]!) - x(edges[i]!), bottom - top)
      }
    } else if (stereo && mono > 20) {
      g.fillStyle = '#80c5ff15'
      g.fillRect(left, top, x(mono) - left, bottom - top)
      line(x(mono), top, x(mono), bottom, '#80c5ff99')
    }
    if (!available || !spectrum) {
      shown[0] = []
      shown[1] = []
      return
    }

    const now = performance.now()
    const elapsed = now - last
    last = now
    const series = taps[stage].map((key, j) => {
      const values = spectrum![key]
      const levels = shown[j]!
      for (const [i, value] of values.entries()) {
        const old = levels[i] ?? value
        levels[i] = old + (value - old) * (1 - Math.exp(-elapsed / (value > old ? 32 : 215)))
      }
      return levels
    })
    const at = (i: number) => left + (i / (series[0]!.length - 1)) * (right - left)
    const trace = (values: number[], ink: string, filled: boolean) => {
      g.beginPath()
      values.forEach((v, i) => g.lineTo(at(i), y(v)))
      g.lineJoin = 'round'
      g.lineWidth = filled ? 1.8 : 1.2
      g.strokeStyle = ink
      g.stroke()
      if (filled) {
        g.lineTo(right, bottom)
        g.lineTo(left, bottom)
        const gradient = g.createLinearGradient(0, top, 0, bottom)
        gradient.addColorStop(0, ink + '88')
        gradient.addColorStop(1, ink + '06')
        g.fillStyle = gradient
        g.fill()
      }
    }
    if (crossovers) {
      for (const [i, c] of bandColors.entries()) {
        const a = x(edges[i]!),
          b = x(edges[i + 1]!)
        g.save()
        g.beginPath()
        g.rect(a, top, b - a, bottom - top)
        g.clip()
        trace(series[1]!, c, true)
        g.restore()
        if (i > 0) line(a, top, a, bottom, c + '99')
        if (b - a > 62) {
          g.fillStyle = c
          g.fillText(
            t((['sound.low', 'sound.lowmid', 'sound.highmid', 'sound.high'] as const)[i]!),
            (a + b) / 2,
            top + 13,
          )
        }
      }
    } else trace(series[1]!, color, true)
    if (!stereo) g.setLineDash([3, 3])
    trace(series[0]!, secondary, stereo)
    g.setLineDash([])
    if (cursor !== null) {
      const k = Math.round(
        Math.max(0, Math.min(1, (cursor - left) / (right - left))) * (series[0]!.length - 1),
      )
      const hz = 20 * 1000 ** (k / (series[0]!.length - 1))
      const px = at(k)
      g.lineWidth = 1
      line(px, top, px, bottom, '#ffffffaa')
      const bx = px + 154 < width ? px + 7 : px - 151
      g.fillStyle = '#090d16ed'
      g.beginPath()
      g.roundRect(bx, top, 144, 58, 5)
      g.fill()
      g.textAlign = 'left'
      g.font = '11px ui-monospace, monospace'
      g.fillStyle = '#fff'
      g.fillText(frequencyLabel(hz) + ' Hz', bx + 9, top + 15)
      for (const [i, values] of series.entries()) {
        g.fillStyle = i ? color : secondary
        g.fillText(
          (i ? second : first) + ' ' + values[k]!.toFixed(1) + ' dB',
          bx + 9,
          top + 32 + i * 15,
        )
        g.beginPath()
        g.arc(px, y(values[k]!), 3, 0, Math.PI * 2)
        g.fill()
      }
    }
  })
</script>

<div class="scope" role="img" aria-label={t(`sound.${stage}`) + ' · ' + t('sound.analyzer')}>
  <div class="legend">
    <span class="font-semibold tracking-widest">RTA</span>
    <span class={['key', { dashed: !stereo }]} style:--line-color={secondary}>{first}</span>
    <span class="key" style:--line-color={colors[stage]}>{second}</span>
    <span class="ml-auto">{bypass ? t('sound.off') : 'dB · Hz'}</span>
  </div>
  <canvas
    class={{ wide: !!crossovers }}
    bind:this={canvas}
    bind:clientWidth={width}
    onpointermove={(e) => (cursor = e.offsetX)}
    onpointerleave={() => (cursor = null)}
    onpointercancel={() => (cursor = null)}
  ></canvas>
  {#if !available}<div class="waiting">{t('sound.no_signal')}</div>{/if}
</div>

<style>
  .scope {
    position: relative;
    overflow: hidden;
    background: #0b0f17;
    color: #ccd5e6;
    border: 1px solid #ffffff18;
    border-radius: 10px;
  }
  .legend {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px 14px;
    font-size: 11px;
    padding: 9px 12px 3px;
    font-variant-numeric: tabular-nums;
  }
  .key {
    display: flex;
    gap: 5px;
    align-items: center;
  }
  .key::before {
    content: '';
    width: 15px;
    border-top: 2px solid var(--line-color);
  }
  .dashed::before {
    border-top-style: dashed;
  }
  canvas {
    display: block;
    cursor: crosshair;
    width: 100%;
    height: 156px;
  }
  .wide {
    height: 192px;
  }
  .waiting {
    position: absolute;
    inset: 48% 0 auto;
    text-align: center;
    font-size: 12px;
    color: #adb9ca;
    pointer-events: none;
  }
</style>
