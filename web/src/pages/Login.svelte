<script lang="ts">
  import { t } from '../lib/i18n.svelte'
  import { session } from '../lib/session.svelte'
  import { errorText } from '../lib/toast.svelte'
  import Field from '../ui/Field.svelte'
  import Language from '../ui/Language.svelte'
  import Logo from '../ui/Logo.svelte'

  let name = $state('')
  let password = $state('')
  let busy = $state(false)
  let problem = $state('')

  async function submit(e: SubmitEvent) {
    e.preventDefault()
    busy = true
    problem = ''
    try {
      await session.login(name, password)
    } catch (e) {
      problem = errorText(e)
    }
    busy = false
  }
</script>

<main class="grid min-h-dvh place-items-center p-4">
  <form class="panel grid w-full max-w-sm gap-4 p-7 shadow-float!" onsubmit={submit}>
    <div class="mb-1 grid gap-4">
      <Logo class="size-12" />
      <h1>Sonium</h1>
    </div>
    <Field label={t('user.name')}>
      <input class="input" bind:value={name} required autocomplete="username" />
    </Field>
    <Field label={t('user.password')}>
      <input
        class="input"
        type="password"
        bind:value={password}
        required
        autocomplete="current-password"
      />
    </Field>
    {#if problem}<p class="text-sm text-bad" role="alert">{problem}</p>{/if}
    <button class="btn btn-primary min-h-11!" disabled={busy}>{t('login')}</button>
    <Language class="mt-2 justify-self-center" />
  </form>
</main>
