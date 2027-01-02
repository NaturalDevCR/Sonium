<script lang="ts">
  import { live } from './lib/live.svelte'
  import { session } from './lib/session.svelte'
  import Login from './pages/Login.svelte'
  import Password from './pages/Password.svelte'
  import Shell from './pages/Shell.svelte'
  import Overlays from './ui/Overlays.svelte'

  const inside = $derived(!!session.user && !session.user.must_change_password)
  if (session.user) session.refresh().catch(() => {})
  $effect(() => {
    if (!inside) return
    live.start()
    return () => live.stop()
  })
</script>

{#if inside}
  <Shell />
{:else if session.user}
  <Password />
{:else}
  <Login />
{/if}
<Overlays />
