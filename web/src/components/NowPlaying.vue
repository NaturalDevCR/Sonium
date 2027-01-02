<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import type { StreamMetadata } from '@/lib/api';

const props = defineProps<{
  metadata: StreamMetadata;
  playing: boolean;
}>();

const artworkFailed = ref(false);
watch(() => props.metadata.artwork_url, () => { artworkFailed.value = false; });
const artwork = computed(() => (artworkFailed.value ? null : props.metadata.artwork_url));
const details = computed(() => [props.metadata.artist, props.metadata.album].filter(Boolean).join(' · '));

const now = ref(Date.now());
let timer: ReturnType<typeof setInterval> | undefined;
onMounted(() => { timer = setInterval(() => { now.value = Date.now(); }, 1000); });
onUnmounted(() => clearInterval(timer));

// The published position only advances while the stream plays.
const positionMs = computed(() => {
  const { position_ms, position_updated_at, duration_ms } = props.metadata;
  if (position_ms == null) return null;
  const elapsed = props.playing && position_updated_at
    ? Math.max(0, now.value - Date.parse(position_updated_at))
    : 0;
  return Math.min(position_ms + elapsed, duration_ms ?? Infinity);
});

function clock(ms: number) {
  const total = Math.floor(ms / 1000);
  const [h, m, s] = [Math.floor(total / 3600), Math.floor(total / 60) % 60, total % 60];
  const pad = (n: number) => String(n).padStart(2, '0');
  return h ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
}
</script>

<template>
  <div class="flex items-center gap-3 min-w-0">
    <img
      v-if="artwork"
      :src="artwork"
      alt=""
      referrerpolicy="no-referrer"
      class="w-12 h-12 rounded-lg object-cover border border-white/[0.08] shrink-0"
      @error="artworkFailed = true"
    />
    <div v-else class="w-12 h-12 rounded-lg bg-white/[0.04] border border-white/[0.08] flex items-center justify-center shrink-0">
      <span class="mdi mdi-music-note text-slate-500 text-lg"></span>
    </div>
    <div class="min-w-0 flex-1">
      <p class="text-sm font-medium text-slate-200 truncate">{{ metadata.title || details }}</p>
      <p v-if="metadata.title && details" class="text-[11px] text-slate-500 truncate">{{ details }}</p>
      <div v-if="positionMs !== null" class="flex items-center gap-2 mt-1">
        <span class="text-[10px] text-slate-500 font-mono">{{ clock(positionMs) }}</span>
        <template v-if="metadata.duration_ms">
          <div class="flex-1 h-1 rounded-full bg-white/[0.06]">
            <div
              class="h-full rounded-full bg-gradient-to-r from-cyan-400 to-violet-400"
              :style="{ width: `${(positionMs / metadata.duration_ms) * 100}%` }"
            ></div>
          </div>
          <span class="text-[10px] text-slate-500 font-mono">{{ clock(metadata.duration_ms) }}</span>
        </template>
      </div>
    </div>
  </div>
</template>
