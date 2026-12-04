import assert from 'node:assert/strict';
import { after, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';

const vite = await createServer({
  root: fileURLToPath(new URL('..', import.meta.url)),
  configFile: false,
  optimizeDeps: { noDiscovery: true },
  server: { middlewareMode: true, ws: false, hmr: false, watch: null },
});
after(() => vite.close());
const { api, setApiToken } = await vite.ssrLoadModule('/src/lib/api.ts');

test('catalog requests fresh running values', async t => {
  const catalog = {
    version: 1,
    profiles: [{ name: 'multiroom', label: 'Multiroom', description: 'Native clock',
      latency_target_ms: [200, 1000], clock_mode: 'native', transport: 'tcp', experimental: false }],
    running: null,
  };
  const fetch = t.mock.method(globalThis, 'fetch', async () => Response.json(catalog));

  assert.deepEqual(await api.profiles(), catalog);
  assert.equal(fetch.mock.calls[0].arguments[0], '/api/config/profiles');
  assert.equal(fetch.mock.calls[0].arguments[1].cache, 'no-store');
});

test('a missing TOML file can be treated as an empty editor when explicitly requested', async t => {
  t.mock.method(globalThis, 'fetch', async () => new Response('Server is using defaults', { status: 404 }));

  assert.equal(await api.configRaw({ allowMissing: true }), '');
  await assert.rejects(api.configRaw(), /404/);
});

test('preview sends the edited TOML and explicit experimental selection without saving', async t => {
  const requests = [];
  const preview = {
    draft: '[profile]\nname = "resilient"\n',
    selection: { name: 'resilient', version: 1, allow_experimental: true },
    status: 'experimental',
    valid: true,
    values: {
      clock_mode: 'system', fallback: ['native'], transport: 'rist', buffer_ms: 200,
      chunk_ms: 10, output_prefill_ms: 0, auto_buffer: true, strict_clock: false,
      strict_transport: false,
    },
    overrides: ['server.audio.buffer_ms'],
    warnings: ['Experimental transport'],
    recommendation: null,
    requires_restart: true,
  };
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    requests.push({ url, options });
    return Response.json(preview);
  });
  setApiToken('test-token');
  t.after(() => setApiToken(null));

  const config = '# unsaved changes\n[server.audio]\nbuffer_ms = 200\n';
  const signal = new AbortController().signal;
  const result = await api.previewProfile({ config, profile: preview.selection }, signal);

  assert.deepEqual(result, preview);
  assert.equal(requests.length, 1);
  assert.equal(requests[0].url, '/api/config/profiles/preview');
  assert.equal(requests[0].options.method, 'POST');
  assert.equal(requests[0].options.headers.Authorization, 'Bearer test-token');
  assert.equal(requests[0].options.signal, signal);
  assert.deepEqual(JSON.parse(requests[0].options.body), { config, profile: preview.selection });
});

test('validating the editor directly omits a replacement profile', async t => {
  const requests = [];
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    requests.push({ url, options });
    return Response.json({
      draft: '', selection: null, status: 'unsupported', valid: false, values: null,
      overrides: [], warnings: ['Invalid TOML'], recommendation: null, requires_restart: false,
    });
  });

  const result = await api.previewProfile({ config: '[sync' });

  assert.equal(result.valid, false);
  assert.deepEqual(result.warnings, ['Invalid TOML']);
  assert.deepEqual(JSON.parse(requests[0].options.body), { config: '[sync' });
});

test('custom profile export sends the unsaved editor document and returns a standalone definition', async t => {
  const config = '[profiles.office]\nversion = 1\n';
  const exported = 'version = 1\nbase = "multiroom"\n';
  const fetch = t.mock.method(globalThis, 'fetch', async () => Response.json({ draft: config, exported }));
  const request = { config, edit: { action: 'export', name: 'office' } };

  assert.deepEqual(await api.editProfileDocument(request), { draft: config, exported });
  assert.equal(fetch.mock.callCount(), 1);
  const [url, options] = fetch.mock.calls[0].arguments;
  assert.equal(url, '/api/config/profiles/document');
  assert.equal(options.method, 'POST');
  assert.deepEqual(JSON.parse(options.body), request);
});
