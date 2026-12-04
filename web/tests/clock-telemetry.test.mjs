import assert from 'node:assert/strict';
import { after, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createPinia } from 'pinia';
import { createServer } from 'vite';

const vite = await createServer({
  root: fileURLToPath(new URL('..', import.meta.url)),
  configFile: false,
  resolve: { alias: { '@': fileURLToPath(new URL('../src', import.meta.url)) } },
  server: { middlewareMode: true, hmr: false, watch: null },
});
after(() => vite.close());
const { syncStateFromHealth } = await vite.ssrLoadModule('/src/lib/api.ts');
const { useServerStore } = await vite.ssrLoadModule('/src/stores/server.ts');

const legacyIdleReport = {
  underrun_count: 0,
  overrun_count: 0,
  stale_drop_count: 0,
  buffer_depth_ms: 0,
  jitter_ms: 0,
  latency_ms: 0,
  sync_error_to_group_us: 0,
  playout_error_us_p50: 0,
  playout_error_us_p95: 0,
  playout_error_us_p99: 0,
};

test('idle and older reports with placeholder zeroes have unknown sync quality', () => {
  assert.equal(syncStateFromHealth(legacyIdleReport), 'sync_unknown');
});

test('an explicitly sampled zero error is a valid timing measurement', () => {
  assert.equal(syncStateFromHealth({ ...legacyIdleReport, playout_sampled: true }), 'sync_ok');
  assert.equal(syncStateFromHealth({ ...legacyIdleReport, group_comparison_error_us: 0 }), 'sync_ok');
});

test('legacy reports with evidence of playout samples retain sync quality checks', () => {
  assert.equal(syncStateFromHealth({ ...legacyIdleReport, playout_error_us_p95: 7_000 }), 'sync_unstable');
});

test('unmeasured playout errors do not affect a valid comparison to the group target', () => {
  assert.equal(syncStateFromHealth({
    ...legacyIdleReport,
    playout_sampled: false,
    playout_error_us_p95: 7_000,
    group_comparison_error_us: 4_000,
  }), 'sync_degraded');
});

test('moving a client clears its previous group comparison until a new report arrives', () => {
  const store = useServerStore(createPinia());
  const report = { ...legacyIdleReport, group_comparison_error_us: -300, clock_uncertainty_us: 20 };
  store.clients = [
    { id: 'speaker', group_id: 'kitchen', status: 'connected', health: report },
    { id: 'other', group_id: 'kitchen', status: 'connected', health: report },
  ];

  store.applyEvent({ type: 'client_group_changed', client_id: 'speaker', group_id: 'den' });

  assert.equal(store.clientsById.speaker.group_id, 'den');
  assert.equal(store.clientsById.speaker.health.group_comparison_error_us, null);
  assert.equal(store.clientsById.speaker.health.clock_uncertainty_us, 20);
  assert.equal(store.clientsById.other.health.group_comparison_error_us, -300);

  store.applyEvent({ type: 'client_health', client_id: 'speaker', health: { ...report, group_comparison_error_us: 45 } });
  assert.equal(store.clientsById.speaker.health.group_comparison_error_us, 45);
});
