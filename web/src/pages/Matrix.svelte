<script lang="ts">
  import { api } from '../lib/api'
  import { streamName } from '../lib/format'
  import { t } from '../lib/i18n.svelte'
  import { live } from '../lib/live.svelte'
  import { attempt } from '../lib/toast.svelte'
  import Empty from '../ui/Empty.svelte'

  const d = $derived(live.data)
</script>

<header>
  <h1>{t('nav.matrix')}</h1>
  <p class="hint mt-1">{t('matrix.hint')}</p>
</header>

{#if d.groups.length && d.streams.length}
  <div class="panel overflow-x-auto">
    <table class="table">
      <thead>
        <tr>
          <th class="sticky left-0 z-1 bg-panel">{t('zone')}</th>
          {#each d.streams as s (s.id)}
            <th class="text-center!">
              <span class="inline-flex items-center gap-1.5">
                <span
                  class="size-2 rounded-full {s.status === 'playing' ? 'bg-good' : 'bg-soft/50'}"
                ></span>
                {streamName(s)}
              </span>
            </th>
          {/each}
        </tr>
      </thead>
      <tbody>
        {#each d.groups as g (g.id)}
          <tr>
            <th scope="row" class="sticky left-0 z-1 bg-panel text-sm! text-ink!">
              {g.name}
              <span class="num ml-1 font-normal text-soft">{g.client_ids.length}</span>
            </th>
            {#each d.streams as s (s.id)}
              {const on = $derived(g.stream_id === s.id)}
              <td class="p-0!">
                <label class="grid min-h-12 min-w-24 place-items-center hover:bg-ink/5">
                  <input
                    type="radio"
                    class="peer sr-only"
                    name="zone-{g.id}"
                    checked={on}
                    aria-label="{g.name}: {streamName(s)}"
                    onchange={() => attempt(() => api.setGroupStream(g.id, s.id))}
                  />
                  <span
                    class="size-6 rounded-md border-2 peer-focus-visible:outline-2 peer-focus-visible:outline-accent {on
                      ? 'border-accent bg-accent'
                      : 'border-line'}"
                  ></span>
                </label>
              </td>
            {/each}
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{:else}
  <div class="panel"><Empty text={t('matrix.empty')} /></div>
{/if}
