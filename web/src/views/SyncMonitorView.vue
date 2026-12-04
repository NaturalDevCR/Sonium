<script setup lang="ts">
import { computed, onMounted, onUnmounted } from 'vue';
import { useServerStore } from '@/stores/server';
import { hasPlayoutSamples, syncStateFromHealth, type SyncState } from '@/lib/api';
import { formatMeasurement } from '@/lib/format';
import SyncIndicator from '@/components/SyncIndicator.vue';

const store = useServerStore();

onMounted(() => store.init());
onUnmounted(() => store.stopLiveUpdates());

const statusBySyncState = {
  sync_ok: 'good',
  sync_degraded: 'fair',
  sync_unstable: 'poor',
  sync_unknown: 'unknown',
} as const satisfies Record<SyncState, string>;

const clientSync = computed(() => store.connectedClients.map(client => {
  const report = client.health;
  const sampled = hasPlayoutSamples(report);
  const status = statusBySyncState[syncStateFromHealth(report)];
  const groupError = client.group_id ? report?.group_comparison_error_us : undefined;
  return {
    id: client.id,
    name: client.display_name || client.hostname,
    groupId: client.group_id,
    status,
    groupError,
    measurements: [
      { label: 'Network jitter', value: formatMeasurement(report?.jitter_ms, 'ms', 1) },
      { label: 'Buffer occupancy', value: formatMeasurement(report?.buffer_depth_ms, 'ms') },
      { label: 'Group target error', value: formatMeasurement(groupError, 'µs') },
      { label: 'Software playout error p50', value: formatMeasurement(sampled ? report?.playout_error_us_p50 : null, 'µs') },
      { label: 'Software playout error p95', value: formatMeasurement(sampled ? report?.playout_error_us_p95 : null, 'µs') },
      { label: 'Software playout error p99', value: formatMeasurement(sampled ? report?.playout_error_us_p99 : null, 'µs') },
      { label: 'Effective clock mode', value: report?.effective_clock_mode ?? '—' },
      { label: 'Clock offset', value: formatMeasurement(report?.clock_offset_us, 'µs') },
      { label: 'Clock uncertainty', value: formatMeasurement(report?.clock_uncertainty_us, 'µs') },
      { label: 'Audio device drift estimate', value: formatMeasurement(report?.audio_device_drift_ppm, 'ppm', 2) },
      { label: 'Resampling correction applied', value: formatMeasurement(report?.resample_ratio_ppm_applied, 'ppm') },
      { label: 'Playout deadline misses', value: formatMeasurement(report?.playout_deadline_misses) },
      { label: 'Audio callback duration p99', value: formatMeasurement(report?.callback_xrun_us_p99 || null, 'µs') },
      { label: 'Audio backend output latency', value: formatMeasurement(report?.output_latency_us || null, 'µs') },
    ],
  };
}));

const maxGroupError = computed(() => {
  const groups = new Map<string, { count: number; maxError: number }>();
  for (const { groupId, groupError } of clientSync.value) {
    if (groupError == null) continue;
    const group = groups.get(groupId) ?? { count: 0, maxError: 0 };
    group.count++;
    group.maxError = Math.max(group.maxError, Math.abs(groupError));
    groups.set(groupId, group);
  }

  const comparableGroups = [...groups.values()].filter(group => group.count >= 2);
  return comparableGroups.length ? Math.max(...comparableGroups.map(group => group.maxError)) : null;
});

const overall = computed(() => {
  const statuses = clientSync.value.map(client => client.status);
  const total = statuses.length;
  const poor = statuses.filter(status => status === 'poor').length;
  const fair = statuses.filter(status => status === 'fair').length;
  if (poor) return { status: 'poor' as const, issues: poor + fair, total };
  if (fair) return { status: 'fair' as const, issues: fair, total };
  if (total && statuses.every(status => status === 'good')) return { status: 'good' as const, issues: 0, total };
  return { status: 'unknown' as const, issues: 0, total };
});
</script>

<template>
  <div class="max-w-3xl mx-auto space-y-5">
    <!-- Overall Status Card -->
    <div class="glass p-5 flex items-center justify-between">
      <div class="flex items-center gap-4">
        <div
          class="w-12 h-12 rounded-2xl flex items-center justify-center"
          :class="overall.status === 'good' ? 'bg-emerald-500/10 border border-emerald-500/20' :
                  overall.status === 'fair' ? 'bg-amber-500/10 border border-amber-500/20' :
                  overall.status === 'poor' ? 'bg-rose-500/10 border border-rose-500/20' :
                  'bg-slate-500/10 border border-slate-500/20'"
        >
          <span class="mdi text-xl"
            :class="overall.status === 'good' ? 'mdi-check-circle text-emerald-400' :
                    overall.status === 'fair' ? 'mdi-alert-circle text-amber-400' :
                    overall.status === 'poor' ? 'mdi-close-circle text-rose-400' :
                    'mdi-help-circle text-slate-500'"
          ></span>
        </div>
        <div>
          <div class="text-sm font-semibold text-white">
            {{ overall.status === 'good' ? 'Sync is healthy' :
               overall.status === 'fair' ? 'Sync could be better' :
               overall.status === 'poor' ? 'Sync issues detected' : 'Sync status unknown' }}
          </div>
          <div class="text-xs text-slate-500">
            {{ overall.total }} clients · {{ overall.issues }} issues
          </div>
          <div v-if="maxGroupError != null" class="text-xs text-slate-400 mt-0.5">
            Largest software group target error {{ formatMeasurement(maxGroupError, 'µs') }}
          </div>
        </div>
      </div>
      <SyncIndicator :status="overall.status" :issue-count="overall.issues" :total-count="overall.total" />
    </div>

    <section class="space-y-3">
      <div class="px-1">
        <h2 class="text-xs font-semibold text-slate-400 uppercase tracking-wider">Client Sync Status</h2>
        <p v-if="clientSync.length" class="text-xs text-slate-400 mt-1">
          Playout and group target errors are software timing estimates. Acoustic alignment requires an audio measurement.
        </p>
      </div>

      <div v-if="clientSync.length === 0" class="glass p-10 text-center animate-fade-up">
        <span class="mdi mdi-speaker-off text-3xl text-slate-700 block mb-3"></span>
        <p class="text-sm text-slate-500">No clients connected</p>
      </div>

      <div v-for="client in clientSync" :key="client.id" class="glass p-4 animate-fade-up">
        <div class="flex items-center justify-between gap-3 mb-3">
          <h3 class="text-sm font-medium text-white break-words min-w-0">{{ client.name }}</h3>
          <SyncIndicator
            :status="client.status"
            :issue-count="client.status === 'fair' || client.status === 'poor' ? 1 : 0"
            :total-count="1"
          />
        </div>
        <dl class="grid grid-cols-2 sm:grid-cols-3 gap-3 pt-3 border-t border-white/[0.04]">
          <div v-for="measurement in client.measurements" :key="measurement.label" class="min-w-0">
            <dt class="text-xs text-slate-400">{{ measurement.label }}</dt>
            <dd class="text-sm font-mono font-medium text-slate-200 break-words">{{ measurement.value }}</dd>
          </div>
        </dl>
      </div>
    </section>
  </div>
</template>
