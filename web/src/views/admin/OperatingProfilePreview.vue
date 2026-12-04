<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, shallowRef, watch } from 'vue';
import { api, type ProfileCatalog, type ProfilePreview, type ProfilePreviewRequest, type ProfileValues } from '@/lib/api';
import { formatMeasurement } from '@/lib/format';
import OperatingProfileManager from './OperatingProfileManager.vue';

const props = defineProps<{ config: string; disabled: boolean }>();
const emit = defineEmits<{ 'use-draft': [draft: string, source: string] }>();

const namedCustom = '__named_custom__';
const catalog = shallowRef<ProfileCatalog | null>(null);
const catalogError = ref<string | null>(null);
const selected = ref('');
const customName = ref('');
const allowExperimental = ref(false);
const previewError = ref<string | null>(null);
const previewRequest = shallowRef<AbortController | null>(null);
const staged = shallowRef<{ result: ProfilePreview; source: string } | null>(null);
let catalogRequest: AbortController | null = null;

const profileName = computed(() => selected.value === namedCustom ? customName.value.trim() : selected.value);
const selectedProfile = computed(() => catalog.value?.profiles.find(profile => profile.name === selected.value));
const result = computed(() => staged.value?.result);
const effective = computed(() => result.value?.effective ?? catalog.value?.effective);
const latencyTarget = computed(() => result.value?.latency_target_ms ?? selectedProfile.value?.latency_target_ms);
const canPreview = computed(() => catalog.value && !props.disabled && !previewRequest.value
  && (selected.value !== namedCustom || profileName.value !== ''));
const canUseDraft = computed(() => {
  const preview = staged.value;
  return !props.disabled && !!preview && preview.source === props.config
    && preview.result.valid && preview.result.status !== 'unsupported' && preview.result.draft !== props.config;
});

const statusLabels: Record<ProfilePreview['status'], string> = {
  available: 'Available',
  available_with_warnings: 'Available with warnings',
  experimental: 'Experimental',
  unsupported: 'Unsupported',
  degraded: 'Degraded',
};

const settingRows: { label: string; display: (settings: ProfileValues) => string }[] = [
  { label: 'Clock mode', display: settings => settings.clock_mode },
  { label: 'Clock fallback order', display: settings => settings.fallback.join(' → ') || 'None' },
  { label: 'Media transport', display: settings => settings.transport },
  { label: 'Buffer', display: settings => `${settings.buffer_ms} ms` },
  { label: 'Chunk', display: settings => `${settings.chunk_ms} ms` },
  { label: 'Output prefill', display: settings => `${settings.output_prefill_ms} ms` },
  { label: 'Automatic buffer', display: settings => settings.auto_buffer ? 'On' : 'Off' },
  { label: 'Strict clock', display: settings => settings.strict_clock ? 'On' : 'Off' },
  {
    label: 'Automatic buffer decrease',
    display: settings => {
      if (!settings.auto_buffer || settings.auto_buffer_step_down_ms === 0) return 'Off';
      return settings.auto_buffer_step_down_ms === undefined ? '—' : `${settings.auto_buffer_step_down_ms} ms`;
    },
  },
  { label: 'Strict transport', display: settings => settings.strict_transport ? 'On' : 'Off' },
];

function labelFor(name: string): string {
  return catalog.value?.profiles.find(profile => profile.name === name)?.label ?? name;
}

async function loadCatalog() {
  catalogRequest?.abort();
  const controller = new AbortController();
  catalogRequest = controller;
  catalogError.value = null;
  try {
    const profiles = await api.profiles(controller.signal);
    if (!controller.signal.aborted) catalog.value = profiles;
  } catch (error) {
    if (!controller.signal.aborted) catalogError.value = error instanceof Error ? error.message : String(error);
  }
}

function clearPreview() {
  previewRequest.value?.abort();
  previewRequest.value = null;
  staged.value = null;
  previewError.value = null;
}

watch(profileName, () => { allowExperimental.value = false; }, { flush: 'sync' });
watch([() => props.config, () => props.disabled, selected, profileName, allowExperimental], clearPreview, { flush: 'sync' });

onMounted(loadCatalog);
onUnmounted(() => {
  catalogRequest?.abort();
  previewRequest.value?.abort();
});

async function loadPreview() {
  if (!canPreview.value || !catalog.value) return;
  clearPreview();
  const controller = new AbortController();
  previewRequest.value = controller;
  const source = props.config;
  const request: ProfilePreviewRequest = { config: source };
  if (profileName.value) {
    request.profile = {
      name: profileName.value,
      version: catalog.value.version,
      allow_experimental: allowExperimental.value,
    };
  }

  try {
    const result = await api.previewProfile(request, controller.signal);
    if (!controller.signal.aborted) staged.value = { result, source };
  } catch (error) {
    if (!controller.signal.aborted) previewError.value = error instanceof Error ? error.message : String(error);
  } finally {
    if (previewRequest.value === controller) previewRequest.value = null;
  }
}

function useDraft() {
  if (canUseDraft.value && staged.value) {
    emit('use-draft', staged.value.result.draft, staged.value.source);
  }
}
</script>

<template>
  <section class="card p-4 sm:p-5 space-y-4" aria-label="Operating profiles">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <h2 class="text-sm font-semibold text-white">Operating profiles</h2>
      <p v-if="catalog?.running_selection" class="text-xs text-slate-400">
        Running <span class="text-slate-200">{{ labelFor(catalog.running_selection.name) }}</span>
        · Version {{ catalog.running_selection.version }}
      </p>
    </div>

    <div v-if="catalogError" class="flex flex-wrap items-center gap-x-3 gap-y-1 text-sm">
      <p class="text-amber-300" role="alert">Could not load operating profiles. {{ catalogError }}</p>
      <button type="button" class="text-cyan-300 hover:underline" @click="loadCatalog">Retry</button>
    </div>
    <p v-else-if="!catalog" class="text-sm text-slate-400" role="status">Loading operating profiles…</p>

    <template v-else>
      <div v-if="effective" class="rounded-lg border border-slate-800 px-3 py-2.5">
        <h3 class="text-xs font-semibold text-slate-300">Observed software telemetry</h3>
        <dl class="mt-2 grid grid-cols-2 gap-2 text-xs sm:grid-cols-3 xl:grid-cols-5">
          <div>
            <dt class="text-slate-400">Effective clock</dt>
            <dd class="font-mono text-slate-200">{{ effective.clock_mode ?? '—' }}</dd>
          </div>
          <div>
            <dt class="text-slate-400">Effective transport</dt>
            <dd class="font-mono text-slate-200">{{ effective.transport ?? '—' }}</dd>
          </div>
          <div>
            <dt class="text-slate-400">Clients observed</dt>
            <dd class="font-mono text-slate-200">{{ formatMeasurement(effective.observed_clients) }}</dd>
          </div>
          <div>
            <dt class="text-slate-400">Max reported device latency</dt>
            <dd class="font-mono text-slate-200">{{ formatMeasurement(effective.max_device_latency_ms, 'ms', 2) }}</dd>
          </div>
          <div>
            <dt class="text-slate-400">Max client p95 playout error</dt>
            <dd class="font-mono text-slate-200">{{ formatMeasurement(effective.max_playout_error_p95_ms, 'ms', 2) }}</dd>
          </div>
        </dl>
      </div>

      <fieldset :disabled="disabled" class="space-y-3 disabled:opacity-60">
        <div class="flex flex-wrap items-end gap-3">
          <label class="flex min-w-44 flex-col gap-1 text-xs text-slate-400">
            Profile
            <select v-model="selected" class="rounded-lg border border-slate-700 bg-slate-950 px-3 py-2 text-sm text-slate-200">
              <option value="">Current editor settings</option>
              <option v-for="profile in catalog.profiles" :key="profile.name" :value="profile.name">
                {{ profile.label }}{{ profile.experimental ? ' (experimental)' : '' }}
              </option>
              <option :value="namedCustom">Custom profile name</option>
            </select>
          </label>
          <label v-if="selected === namedCustom" class="flex flex-col gap-1 text-xs text-slate-400">
            Profile name in TOML
            <input v-model="customName" class="rounded-lg border border-slate-700 bg-slate-950 px-3 py-2 text-sm text-slate-200" autocomplete="off" />
          </label>
          <button
            type="button" :disabled="!canPreview" @click="loadPreview"
            class="rounded-lg border border-slate-700 px-3 py-2 text-sm font-medium text-slate-200 hover:bg-slate-800 disabled:opacity-50"
          >
            {{ previewRequest ? 'Checking…' : 'Preview' }}
          </button>
        </div>

        <div v-if="selectedProfile || latencyTarget" class="text-xs text-slate-400 space-y-1">
          <p v-if="selectedProfile">{{ selectedProfile.description }}</p>
          <p v-if="selectedProfile?.clock_mode && selectedProfile.transport">
            Profile defaults <code>{{ selectedProfile.clock_mode }}</code> · <code>{{ selectedProfile.transport }}</code>
          </p>
          <p v-if="latencyTarget">
            Latency target {{ latencyTarget.join('–') }} ms
          </p>
        </div>

        <label v-if="selected" class="flex w-fit items-center gap-2 text-xs text-slate-300">
          <input v-model="allowExperimental" type="checkbox" class="accent-cyan-400" />
          Allow experimental settings for this profile
        </label>
      </fieldset>

      <p v-if="previewError" class="text-sm text-rose-300" role="alert">{{ previewError }}</p>

      <div v-if="result" class="space-y-3 border-t border-white/[0.06] pt-3">
        <div class="flex flex-wrap items-center gap-x-3 gap-y-1" role="status">
          <h3 class="text-sm font-semibold text-slate-200">
            {{ result.selection ? labelFor(result.selection.name) : 'Current editor settings' }}
          </h3>
          <span class="text-xs font-medium" :class="!result.valid || result.status === 'unsupported' ? 'text-rose-300' : result.status === 'available' ? 'text-emerald-300' : 'text-amber-300'">
            {{ statusLabels[result.status] }}
          </span>
          <span v-if="!result.valid" class="text-xs text-rose-300">Validation failed</span>
          <span v-else-if="result.requires_restart" class="text-xs text-amber-300">Restart required</span>
        </div>

        <ul v-if="result.warnings.length" class="list-disc space-y-1 pl-4 text-xs text-amber-300">
          <li v-for="(warning, index) in result.warnings" :key="index">{{ warning }}</li>
        </ul>

        <div v-if="result.values" class="overflow-x-auto rounded-lg border border-slate-800">
          <table class="w-full text-left text-xs">
            <thead class="bg-slate-900/50 text-slate-400">
              <tr>
                <th scope="col" class="px-3 py-2 font-medium">Setting</th>
                <th scope="col" class="px-3 py-2 font-medium">Running configuration</th>
                <th scope="col" class="px-3 py-2 font-medium">Draft</th>
              </tr>
            </thead>
            <tbody class="divide-y divide-slate-800">
              <tr v-for="row in settingRows" :key="row.label">
                <th scope="row" class="px-3 py-2 font-medium text-slate-400">{{ row.label }}</th>
                <td class="px-3 py-2 font-mono text-slate-400">{{ catalog.running ? row.display(catalog.running) : '—' }}</td>
                <td class="px-3 py-2 font-mono text-slate-200">{{ row.display(result.values) }}</td>
              </tr>
            </tbody>
          </table>
        </div>

        <p v-if="result.overrides.length" class="text-xs text-slate-400">
          Explicit overrides <code class="text-slate-200">{{ result.overrides.join(', ') }}</code>
        </p>
        <p v-if="result.recommendation" class="text-xs text-slate-400">
          <span class="font-semibold text-slate-200">Consider {{ labelFor(result.recommendation.name) }}.</span>
          {{ result.recommendation.reason }}
        </p>

        <details v-if="result.draft" class="text-xs text-slate-300">
          <summary class="w-fit cursor-pointer text-cyan-300">View draft TOML</summary>
          <pre class="mt-2 max-h-64 overflow-auto rounded-lg bg-slate-950 p-3 text-slate-200">{{ result.draft }}</pre>
        </details>

        <div class="flex flex-wrap items-center gap-x-3 gap-y-2">
          <button
            type="button" :disabled="!canUseDraft" @click="useDraft"
            class="rounded-lg bg-blue-600 px-3 py-2 text-sm font-medium text-white hover:bg-blue-500 disabled:opacity-50"
          >
            Use draft
          </button>
          <p v-if="result.valid && result.draft === config" class="text-xs text-slate-400">The draft already matches the editor.</p>
          <p v-else-if="canUseDraft" class="text-xs text-slate-400">Review the draft in the editor before saving.</p>
        </div>
      </div>

      <OperatingProfileManager
        :config="config" :profiles="catalog.profiles" :disabled="disabled"
        @use-draft="(draft, source) => emit('use-draft', draft, source)"
      />
    </template>
  </section>
</template>
