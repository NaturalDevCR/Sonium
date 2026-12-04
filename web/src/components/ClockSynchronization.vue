<script setup lang="ts">
import { computed } from 'vue';
import { formatMeasurement } from '@/lib/format';
import { useServerStore } from '@/stores/server';

const server = useServerStore();
const clock = computed(() => server.clockStatus);

const stateLabels = {
  native: 'Native',
  synchronized: 'Synchronized',
  holdover: 'Holdover',
  unavailable: 'Unavailable',
};

const stateColors = {
  native: 'text-cyan-300',
  synchronized: 'text-emerald-400',
  holdover: 'text-amber-400',
  unavailable: 'text-rose-400',
};

const recoveryLabels = {
  normal: 'Normal',
  fallback: 'Fallback active',
  qualifying: 'Qualifying recovered provider',
  waiting: 'Waiting for an authorized provider',
};

const providerLabels = {
  available: 'Available',
  unavailable: 'Unavailable',
  unsupported: 'Unsupported',
  unchecked: 'Unchecked',
};

const measurements = computed(() => {
  const status = clock.value;
  if (!status) return [];
  const hardware = status.hardware_timestamping;
  return [
    { label: 'Configured mode', value: status.configured_mode },
    { label: 'Effective mode', value: status.effective_mode ?? 'None' },
    { label: 'Recovery', value: recoveryLabels[status.recovery], detail: status.recovering_mode },
    { label: 'PTP interface', value: status.interface || '—' },
    { label: 'Configured PHC', value: status.configured_phc ?? '—' },
    { label: 'Selected PHC', value: status.phc_device ?? '—' },
    { label: 'PTP domain', value: formatMeasurement(status.ptp_domain) },
    { label: 'PTP grandmaster', value: status.grandmaster ?? '—' },
    { label: 'Hardware timestamping', value: hardware == null ? '—' : hardware ? 'Supported' : 'Unsupported' },
    { label: 'Reference offset', value: formatMeasurement(status.offset_us, 'µs', 2) },
    { label: 'Clock uncertainty', value: formatMeasurement(status.uncertainty_us, 'µs', 2) },
    { label: 'Observed clock drift', value: formatMeasurement(status.drift_ppm, 'ppm', 3) },
    { label: 'Kernel frequency correction', value: formatMeasurement(status.frequency_correction_ppm, 'ppm', 3) },
    { label: 'Last sync age', value: formatMeasurement(status.last_sync_age_ms, 'ms') },
    { label: 'Holdover duration', value: formatMeasurement(status.holdover_ms, 'ms') },
    { label: 'PTP path delay', value: formatMeasurement(status.path_delay_ns, 'ns') },
    { label: 'Fallback transitions', value: formatMeasurement(status.fallback_total) },
    { label: 'Clock discontinuities', value: formatMeasurement(status.discontinuities_total) },
  ];
});

const fallbackHistory = computed(() => clock.value?.fallback_history.slice().reverse() ?? []);
const fallbackDate = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'medium' });
</script>

<template>
  <section class="card p-4 sm:p-5 space-y-4" aria-label="Clock Synchronization">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <h2 class="text-sm font-semibold text-white">Clock Synchronization</h2>
      <span v-if="clock" class="text-xs font-medium" :class="stateColors[clock.state]">
        {{ stateLabels[clock.state] }}
      </span>
    </div>

    <template v-if="clock">
      <p v-if="clock.warning" class="text-sm text-amber-400" role="status">{{ clock.warning }}</p>

      <dl class="grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-3">
        <div v-for="measurement in measurements" :key="measurement.label" class="min-w-0">
          <dt class="text-xs text-slate-400">{{ measurement.label }}</dt>
          <dd class="text-sm font-mono text-slate-200 break-words">
            {{ measurement.value }}
            <span v-if="measurement.detail" class="block text-xs text-slate-400">{{ measurement.detail }}</span>
          </dd>
        </div>
      </dl>

      <div class="border-t border-white/[0.06] pt-3">
        <h3 class="text-xs font-semibold text-slate-300 mb-2">Clock providers</h3>
        <ul v-if="clock.providers.length" class="space-y-2">
          <li v-for="provider in clock.providers" :key="provider.mode" class="text-xs">
            <div class="flex flex-wrap items-baseline gap-x-3 gap-y-0.5">
              <code class="text-slate-200">{{ provider.mode }}</code>
              <span :class="provider.status === 'available' ? 'text-emerald-400' : 'text-slate-400'">
                {{ providerLabels[provider.status] }}
              </span>
              <span class="text-slate-400">{{ provider.authorized ? 'Authorized' : 'Not authorized' }}</span>
            </div>
            <p v-if="provider.warning" class="mt-0.5 text-amber-400">{{ provider.warning }}</p>
          </li>
        </ul>
        <p v-else class="text-xs text-slate-400">Provider status unavailable.</p>
      </div>

      <div class="border-t border-white/[0.06] pt-3">
        <h3 class="text-xs font-semibold text-slate-300 mb-2">Recent fallback history</h3>
        <ol v-if="fallbackHistory.length" class="space-y-2">
          <li v-for="({ at_ms, from, to }, index) in fallbackHistory" :key="index" class="flex flex-wrap gap-x-3 gap-y-0.5 text-xs">
            <time :datetime="new Date(at_ms).toISOString()" class="text-slate-400">{{ fallbackDate.format(at_ms) }}</time>
            <span class="text-slate-200"><code>{{ from }}</code> → <code>{{ to }}</code></span>
          </li>
        </ol>
        <p v-else class="text-xs text-slate-400">No recent fallback transitions.</p>
      </div>
    </template>
    <p v-else class="text-sm text-slate-400" role="status">
      {{ server.statusPending ? 'Loading clock diagnostics…' : 'Clock diagnostics unavailable.' }}
    </p>

    <slot />
  </section>
</template>
