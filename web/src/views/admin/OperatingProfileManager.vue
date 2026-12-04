<script setup lang="ts">
import { computed, onUnmounted, ref, shallowRef, watch } from 'vue';
import { api, type ProfileDocumentEdit, type ProfileSummary } from '@/lib/api';

const props = defineProps<{ config: string; profiles: ProfileSummary[]; disabled: boolean }>();
const emit = defineEmits<{ 'use-draft': [draft: string, source: string] }>();

const action = ref<ProfileDocumentEdit['action']>('create');
const name = ref('');
const base = ref('multiroom');
const sourceName = ref('');
const definition = ref('');
const errorMessage = ref<string | null>(null);
const exported = shallowRef<{ name: string; definition: string } | null>(null);
const activeRequest = shallowRef<AbortController | null>(null);

const edit = computed<ProfileDocumentEdit | null>(() => {
  const profileName = name.value.trim();
  if (!profileName) return null;
  switch (action.value) {
    case 'create':
      return { action: action.value, name: profileName, base: base.value };
    case 'duplicate':
    case 'rename': {
      const source = sourceName.value.trim();
      return source ? { action: action.value, name: profileName, source } : null;
    }
    case 'import':
      return definition.value.trim() ? { action: action.value, name: profileName, definition: definition.value } : null;
    case 'export':
      return { action: action.value, name: profileName };
  }
});

function clearResult() {
  activeRequest.value?.abort();
  activeRequest.value = null;
  errorMessage.value = null;
  exported.value = null;
}

watch([() => props.config, () => props.disabled, action, name, base, sourceName, definition], clearResult, { flush: 'sync' });
onUnmounted(() => activeRequest.value?.abort());

async function submit() {
  if (!edit.value || props.disabled || activeRequest.value) return;
  clearResult();
  const request = { config: props.config, edit: edit.value };
  const controller = new AbortController();
  activeRequest.value = controller;
  try {
    const response = await api.editProfileDocument(request, controller.signal);
    if (controller.signal.aborted) return;
    if (request.edit.action === 'export') {
      if (response.exported != null) {
        exported.value = { name: request.edit.name, definition: response.exported };
      } else {
        errorMessage.value = 'The exported profile definition is unavailable.';
      }
    } else {
      emit('use-draft', response.draft, request.config);
    }
  } catch (error) {
    if (!controller.signal.aborted) errorMessage.value = error instanceof Error ? error.message : String(error);
  } finally {
    if (activeRequest.value === controller) activeRequest.value = null;
  }
}

function download() {
  if (!exported.value) return;
  const url = URL.createObjectURL(new Blob([exported.value.definition], { type: 'application/toml' }));
  const link = document.createElement('a');
  link.href = url;
  link.download = `${exported.value.name}.toml`;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 0);
}
</script>

<template>
  <details class="border-t border-white/[0.06] pt-3 text-xs">
    <summary class="w-fit cursor-pointer font-medium text-cyan-300">Manage custom profiles</summary>
    <form class="mt-3 space-y-3" @submit.prevent="submit">
      <fieldset :disabled="disabled" class="space-y-3 disabled:opacity-60">
        <div class="flex flex-wrap items-end gap-3">
          <label class="flex flex-col gap-1 text-slate-400">
            Action
            <select v-model="action" class="rounded-lg border border-slate-700 bg-slate-950 px-3 py-2 text-sm text-slate-200">
              <option value="create">Create</option>
              <option value="duplicate">Duplicate</option>
              <option value="rename">Rename</option>
              <option value="import">Import</option>
              <option value="export">Export</option>
            </select>
          </label>
          <label v-if="action === 'duplicate' || action === 'rename'" class="flex flex-col gap-1 text-slate-400">
            Source profile name
            <input v-model="sourceName" class="rounded-lg border border-slate-700 bg-slate-950 px-3 py-2 text-sm text-slate-200" autocomplete="off" />
          </label>
          <label class="flex flex-col gap-1 text-slate-400">
            {{ action === 'export' ? 'Profile name' : 'New profile name' }}
            <input v-model="name" class="rounded-lg border border-slate-700 bg-slate-950 px-3 py-2 text-sm text-slate-200" autocomplete="off" />
          </label>
          <label v-if="action === 'create'" class="flex flex-col gap-1 text-slate-400">
            Base profile
            <select v-model="base" class="rounded-lg border border-slate-700 bg-slate-950 px-3 py-2 text-sm text-slate-200">
              <option v-for="profile in profiles" :key="profile.name" :value="profile.name">{{ profile.label }}</option>
            </select>
          </label>
        </div>
        <label v-if="action === 'import'" class="flex flex-col gap-1 text-slate-400">
          Paste a standalone profile definition in TOML
          <textarea v-model="definition" rows="4" class="rounded-lg border border-slate-700 bg-slate-950 px-3 py-2 font-mono text-sm text-slate-200" />
        </label>
        <div class="flex flex-wrap items-center gap-3">
          <button
            type="submit" :disabled="!edit || !!activeRequest"
            class="rounded-lg border border-slate-700 px-3 py-2 text-sm font-medium text-slate-200 hover:bg-slate-800 disabled:opacity-50"
          >
            {{ activeRequest ? 'Working…' : action === 'export' ? 'Export definition' : 'Stage edit' }}
          </button>
          <p v-if="action !== 'export'" class="text-slate-400">Review the staged edit in the TOML editor before saving.</p>
        </div>
      </fieldset>
      <p v-if="errorMessage" class="text-sm text-rose-300" role="alert">{{ errorMessage }}</p>
      <div v-if="exported" class="space-y-2">
        <pre class="max-h-64 overflow-auto rounded-lg bg-slate-950 p-3 text-slate-200">{{ exported.definition }}</pre>
        <button type="button" class="text-cyan-300 hover:underline" @click="download">Download TOML</button>
      </div>
    </form>
  </details>
</template>
