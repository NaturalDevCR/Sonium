<script lang="ts">
  import { X } from '@lucide/svelte'
  import { t } from '../lib/i18n.svelte'
  import { toasts } from '../lib/toast.svelte'
  import { question } from './ask.svelte'

  const open = (node: HTMLDialogElement) => node.showModal()
  /** Dialogs cover everything else, so messages need to be on the same level. */
  const onTop = (node: HTMLElement) => node.showPopover()
</script>

{#if question.current}
  {const q = $derived(question.current)}
  <dialog
    {@attach open}
    onclose={() => q.answer(false)}
    aria-label={q.action}
    class="m-auto w-[calc(100vw-1.5rem)] max-w-md rounded-2xl border border-line bg-panel p-5 text-ink"
  >
    <p class="mb-5">{q.text}</p>
    <div class="flex justify-end gap-2">
      <button class="btn" onclick={() => q.answer(false)}>{t('cancel')}</button>
      <button class="btn btn-primary" onclick={() => q.answer(true)}>{q.action}</button>
    </div>
  </dialog>
{/if}

{#key toasts.raised}
  {#if toasts.list.length}
    <div
      popover="manual"
      {@attach onTop}
      role="status"
      class="fixed inset-x-0 top-auto bottom-20 m-auto grid w-[calc(100vw-1.5rem)] max-w-md gap-2 bg-transparent p-0"
    >
      {#each toasts.list as toast (toast.id)}
        <div
          class="flex items-center gap-3 rounded-xl py-1.5 pr-1.5 pl-4 text-sm font-medium shadow-float {toast.bad
            ? 'bg-bad-soft text-ink'
            : 'bg-ink text-bg'}"
        >
          <span class="min-w-0 grow break-words">{toast.text}</span>
          {#if toast.times > 1}<span class="num shrink-0 opacity-70">×{toast.times}</span>{/if}
          <button class="icon-btn" aria-label={t('close')} onclick={() => toasts.close(toast.id)}>
            <X size={18} />
          </button>
        </div>
      {/each}
    </div>
  {/if}
{/key}
