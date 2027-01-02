<script lang="ts">
  import { Pencil, Plus, Trash2 } from '@lucide/svelte'
  import { api, type Role, type UserView } from '../lib/api'
  import { t } from '../lib/i18n.svelte'
  import { session } from '../lib/session.svelte'
  import { attempt } from '../lib/toast.svelte'
  import { ask } from '../ui/ask.svelte'
  import Dialog from '../ui/Dialog.svelte'
  import Field from '../ui/Field.svelte'

  const ROLES: Role[] = ['viewer', 'operator', 'admin']
  let users = $state.raw<UserView[]>([])
  const load = async () => (users = await api.users())
  attempt(load)

  let editing = $state.raw<UserView | 'new' | null>(null)
  let name = $state('')
  let password = $state('')
  let role = $state<Role>('viewer')
  function edit(user: UserView | 'new') {
    name = ''
    password = ''
    role = user === 'new' ? 'viewer' : user.role
    editing = user
  }
  async function save(e: SubmitEvent) {
    e.preventDefault()
    const user = editing!
    const worked = await attempt(async () => {
      if (user === 'new') await api.createUser(name, password, role)
      else await api.updateUser(user.id, { role, ...(password ? { password } : {}) })
      await load()
    }, t('saved'))
    if (worked) editing = null
  }
  async function remove(user: UserView) {
    if (!(await ask(t('user.delete_ask', { name: user.username }), t('delete')))) return
    await attempt(async () => {
      await api.deleteUser(user.id)
      await load()
    })
  }
</script>

<div class="flex items-center justify-between gap-3">
  <h2>{t('settings.users')}</h2>
  <button class="btn" onclick={() => edit('new')}><Plus size={18} />{t('user.new')}</button>
</div>
<div class="panel divide-y divide-line">
  {#each users as user (user.id)}
    <div class="flex items-center gap-3 py-2 pr-2 pl-4">
      <span class="min-w-0 grow">
        <span class="font-medium">{user.username}</span>
        {#if user.id === session.user?.id}<span class="hint">({t('user.you')})</span>{/if}
        <span class="hint block">{t(`role.${user.role}`)}</span>
      </span>
      <button class="icon-btn" aria-label="{t('edit')}: {user.username}" onclick={() => edit(user)}>
        <Pencil size={17} />
      </button>
      {#if user.id !== session.user?.id}
        <button
          class="icon-btn"
          aria-label="{t('delete')}: {user.username}"
          onclick={() => remove(user)}
        >
          <Trash2 size={17} />
        </button>
      {/if}
    </div>
  {/each}
</div>

{#if editing}
  {const fresh = $derived(editing === 'new')}
  <Dialog
    title={editing === 'new' ? t('user.new') : editing.username}
    onclose={() => (editing = null)}
  >
    <form class="grid gap-4" onsubmit={save}>
      {#if fresh}
        <Field label={t('user.name')}>
          <input class="input" bind:value={name} required autocomplete="off" />
        </Field>
      {/if}
      <Field label={t('role')} hint={t(`role.${role}_hint`)}>
        <select class="input" bind:value={role}>
          {#each ROLES as r (r)}<option value={r}>{t(`role.${r}`)}</option>{/each}
        </select>
      </Field>
      <Field
        label={t(fresh ? 'user.password' : 'password.new')}
        hint={fresh ? t('password.hint') : t('user.keep_password')}
      >
        <input
          class="input"
          type="password"
          bind:value={password}
          required={fresh}
          minlength="8"
          autocomplete="new-password"
        />
      </Field>
      <button class="btn btn-primary justify-self-end">{t('save')}</button>
    </form>
  </Dialog>
{/if}
