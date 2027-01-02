<script lang="ts">
  import { Download, RotateCcw, Trash2, Upload } from '@lucide/svelte'
  import { api, type Backup, type BackupChange, type BackupPart, type Backups } from '../lib/api'
  import type { PartPreview } from '../lib/api'
  import { date, kilobytes } from '../lib/format'
  import { lang, t } from '../lib/i18n.svelte'
  import { live } from '../lib/live.svelte'
  import { attempt } from '../lib/toast.svelte'
  import { ask } from '../ui/ask.svelte'
  import Check from '../ui/Check.svelte'
  import Dialog from '../ui/Dialog.svelte'
  import Empty from '../ui/Empty.svelte'

  /** More changes than this nobody reads. */
  const SHOWN = 12

  let all = $state.raw<Backups | null>(null)
  let busy = $state(false)
  const load = async () => (all = await api.backups())
  // Also when the server is back after restoring.
  $effect(() => {
    if (live.connected) attempt(load)
  })

  const when = (time: string) => date(time, lang.code)
  const parts = (list: BackupPart[]) => list.map((p) => t(`backup.part.${p}`)).join(', ')
  const contents = (b: Backup) =>
    [
      b.zones !== null && t('backup.zones', { count: b.zones }),
      b.speakers !== null && t('backup.speakers', { count: b.speakers }),
      b.parts.includes('users') ? null : t('backup.no_users'),
      kilobytes(b.size),
    ]
      .filter(Boolean)
      .join(' · ')

  async function create() {
    busy = true
    await attempt(async () => {
      await api.createBackup()
      await load()
    }, t('backup.created'))
    busy = false
  }
  async function add(e: Event & { currentTarget: HTMLInputElement }) {
    const input = e.currentTarget
    const file = input.files?.[0]
    if (!file) return
    busy = true
    await attempt(async () => {
      await api.importBackup(await file.text())
      await load()
    }, t('backup.added'))
    // The same file can be chosen again.
    input.value = ''
    busy = false
  }
  async function remove(b: Backup) {
    if (!(await ask(t('backup.delete_ask', { date: when(b.created_at) }), t('delete')))) return
    await attempt(async () => {
      await api.deleteBackup(b.id)
      await load()
    })
  }

  let downloading = $state.raw<Backup | null>(null)
  let withUsers = $state(false)
  async function download() {
    const b = downloading!
    if (await attempt(() => api.downloadBackup(b.id, withUsers && b.parts.includes('users'))))
      downloading = null
  }

  let restoring = $state.raw<Backup | null>(null)
  let preview = $state.raw<PartPreview[] | null>(null)
  let chosen = $state<Partial<Record<BackupPart, boolean>>>({})
  const selected = $derived(
    (preview ?? []).filter((p) => chosen[p.part] && !p.error).map((p) => p.part),
  )
  async function open(b: Backup) {
    preview = null
    restoring = b
    const worked = await attempt(async () => {
      const result = await api.previewBackup(b.id)
      // Accounts only on purpose: nobody should lock themselves out.
      chosen = Object.fromEntries(
        result.map((p) => [p.part, p.changed && !p.error && p.part !== 'users']),
      )
      preview = result
    })
    if (!worked) restoring = null
  }
  async function restore() {
    const id = restoring!.id
    busy = true
    const requested = await attempt(() => api.restoreBackup(id, selected))
    if (requested) {
      restoring = null
      await attempt(() => api.restartServer(), t('backup.restoring'))
    }
    await attempt(load)
    busy = false
  }
  async function restart() {
    if (await ask(t('restart.ask'), t('restart')))
      await attempt(() => api.restartServer(), t('restart.asked'))
  }
  const cancel = () =>
    attempt(async () => {
      await api.cancelRestore()
      await load()
    })

  function describe(c: BackupChange): string {
    const what = t(`backup.what.${c.what}`)
    if (c.what === 'setting' && c.kind === 'changed') return `${c.name}: ${c.from} → ${c.to}`
    if (c.what === 'setting') return `${c.name} = ${c.to ?? c.from}`
    const fields = c.fields?.map((f) => t(`backup.field.${f}`)).join(', ')
    return `${what} ${c.name}${fields ? `: ${fields}` : ''}`
  }
  const SIGNS = { added: '+', removed: '−', changed: '·' }
  const COLORS = { added: 'text-good', removed: 'text-bad', changed: 'text-soft' }
</script>

<section class="flex flex-wrap items-center justify-between gap-3">
  <div class="max-w-prose">
    <h2>{t('settings.backups')}</h2>
    <p class="hint mt-1">{t('backup.hint')}</p>
  </div>
  <div class="flex flex-wrap gap-2">
    <label class="btn cursor-pointer focus-within:outline-2 focus-within:outline-accent">
      <Upload size={17} />{t('backup.add')}
      <input type="file" accept=".json,application/json" class="sr-only" onchange={add} />
    </label>
    <button class="btn btn-primary" disabled={busy} onclick={create}>{t('backup.create')}</button>
  </div>
</section>

{#if all?.pending}
  <section
    class="flex flex-wrap items-center justify-between gap-3 rounded-lg bg-warn-soft py-2 pr-2 pl-4 text-sm"
    role="status"
  >
    <p>
      {t('backup.pending', {
        date: when(all.pending.created_at),
        parts: parts(all.pending.parts),
      })}
    </p>
    <span class="flex gap-2">
      <button class="btn" onclick={cancel}>{t('backup.cancel')}</button>
      <button class="btn" onclick={restart}>{t('restart')}</button>
    </span>
  </section>
{/if}
{#if all?.last}
  {const last = $derived(all.last)}
  <section
    class="rounded-lg px-4 py-2.5 text-sm {last.outcome === 'restored'
      ? 'bg-raised'
      : 'bg-bad-soft'}"
    role="status"
  >
    <p>
      {t(`backup.${last.outcome}`, {
        at: when(last.at),
        date: when(last.backup_created_at),
        parts: parts(last.parts),
      })}
    </p>
    {#if last.error}<p class="mt-1 break-words">{last.error}</p>{/if}
  </section>
{/if}

{#if all}
  {#if all.backups.length}
    <ul class="panel divide-y divide-line">
      {#each all.backups as b (b.id)}
        {const date = $derived(when(b.created_at))}
        <li class="flex flex-wrap items-center gap-x-3 gap-y-1 py-2.5 pr-2 pl-4">
          <div class="min-w-52 grow">
            <p>
              <span class="num font-medium">{date}</span>
              <span class="tag ml-1">{t(`backup.reason.${b.reason}`)}</span>
            </p>
            <p class="hint">{contents(b)}</p>
          </div>
          <div class="flex items-center">
            <button
              class="btn mr-1"
              aria-label="{t('backup.restore')}: {date}"
              onclick={() => open(b)}
            >
              <RotateCcw size={16} />{t('backup.restore')}
            </button>
            <button
              class="icon-btn"
              aria-label="{t('backup.download')}: {date}"
              onclick={() => {
                withUsers = false
                downloading = b
              }}
            >
              <Download size={17} />
            </button>
            <button class="icon-btn" aria-label="{t('delete')}: {date}" onclick={() => remove(b)}>
              <Trash2 size={17} />
            </button>
          </div>
        </li>
      {/each}
    </ul>
  {:else}
    <div class="panel"><Empty text={t('backup.none')} /></div>
  {/if}
{/if}

{#if downloading}
  <Dialog title={t('backup.download')} onclose={() => (downloading = null)}>
    <p>{t('backup.secret')}</p>
    {#if downloading.parts.includes('users')}
      <Check
        label={t('backup.with_users')}
        hint={t('backup.with_users_hint')}
        bind:checked={withUsers}
      />
    {/if}
    {#snippet footer()}
      <button class="btn btn-primary" onclick={download}>{t('backup.download')}</button>
    {/snippet}
  </Dialog>
{/if}

{#if restoring}
  <Dialog
    title={t('backup.restore_title', { date: when(restoring.created_at) })}
    onclose={() => (restoring = null)}
  >
    {#if preview}
      <p class="hint">{t('backup.choose')}</p>
      {#each preview as p (p.part)}
        <section class="grid gap-1.5">
          <Check
            label={t(`backup.part.${p.part}`)}
            hint={p.changed || p.error ? undefined : t('backup.same')}
            checked={chosen[p.part] ?? false}
            disabled={!p.changed || !!p.error}
            onchange={() => (chosen[p.part] = !chosen[p.part])}
          />
          {#if p.error}<p class="text-sm text-bad">{p.error}</p>{/if}
          {#if p.part === 'users' && p.changed}<p class="hint">{t('backup.users_hint')}</p>{/if}
          {#if p.changes.length}
            <ul class="grid gap-0.5 rounded-lg bg-raised px-3 py-2 text-sm">
              {#each p.changes.slice(0, SHOWN) as change, i (i)}
                <li class="flex gap-2 break-all">
                  <span class="w-3 shrink-0 text-center font-semibold {COLORS[change.kind]}">
                    <span aria-hidden="true">{SIGNS[change.kind]}</span>
                    <span class="sr-only">{t(`backup.kind.${change.kind}`)}</span>
                  </span>
                  {describe(change)}
                </li>
              {/each}
              {#if p.changes.length > SHOWN}
                <li class="pl-5 text-soft">
                  {t('backup.more', { count: p.changes.length - SHOWN })}
                </li>
              {/if}
            </ul>
          {:else if p.changed}
            <p class="hint">{t('backup.comments')}</p>
          {/if}
        </section>
      {/each}
      <p class="hint">{t('backup.safety')}</p>
    {:else}
      <p class="hint">{t('busy')}</p>
    {/if}
    {#snippet footer()}
      <button class="btn btn-primary" disabled={busy || !selected.length} onclick={restore}>
        {t('backup.restore_now')}
      </button>
    {/snippet}
  </Dialog>
{/if}
