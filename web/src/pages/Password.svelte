<script lang="ts">
  import { api } from '../lib/api'
  import { t } from '../lib/i18n.svelte'
  import { session } from '../lib/session.svelte'
  import { attempt } from '../lib/toast.svelte'
  import Field from '../ui/Field.svelte'
  import Logo from '../ui/Logo.svelte'

  let password = $state('')
  let again = $state('')
  let busy = $state(false)
  const different = $derived(again !== '' && password !== again)

  async function submit(e: SubmitEvent) {
    e.preventDefault()
    if (password !== again) return
    busy = true
    await attempt(async () => {
      await api.updateUser(session.user!.id, { password })
      await session.refresh()
    })
    busy = false
  }
</script>

<main class="grid min-h-dvh place-items-center p-4">
  <form class="panel grid w-full max-w-sm gap-4 p-7 shadow-float!" onsubmit={submit}>
    <div class="mb-1 grid gap-4">
      <Logo class="size-12" />
      <h1>{t('password.title')}</h1>
      <p class="text-soft">{t('password.intro')}</p>
    </div>
    <Field label={t('password.new')} hint={t('password.hint')}>
      <input
        class="input"
        type="password"
        bind:value={password}
        required
        minlength="8"
        autocomplete="new-password"
      />
    </Field>
    <Field label={t('password.again')}>
      <input
        class="input"
        type="password"
        bind:value={again}
        required
        autocomplete="new-password"
      />
    </Field>
    {#if different}<p class="text-sm text-bad" role="alert">{t('password.different')}</p>{/if}
    <button class="btn btn-primary min-h-11!" disabled={busy || different}>{t('save')}</button>
    <button type="button" class="btn btn-quiet" onclick={() => session.logout()}>
      {t('logout')}
    </button>
  </form>
</main>
