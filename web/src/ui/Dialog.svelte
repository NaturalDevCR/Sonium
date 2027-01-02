<script lang="ts">
  import { X } from '@lucide/svelte'
  import type { Snippet } from 'svelte'
  import { t } from '../lib/i18n.svelte'

  let {
    title,
    onclose,
    children,
    footer,
    wide = false,
  }: {
    title: string
    onclose: () => void
    children: Snippet
    footer?: Snippet
    wide?: boolean
  } = $props()

  const open = (node: HTMLDialogElement) => node.showModal()
</script>

<dialog
  {@attach open}
  {onclose}
  onclick={(e) => e.target === e.currentTarget && e.currentTarget.close()}
  aria-label={title}
  class="m-auto max-h-[92dvh] w-[calc(100vw-1.5rem)] rounded-2xl border border-line bg-panel p-0 text-ink {wide
    ? 'max-w-4xl'
    : 'max-w-lg'}"
>
  <div class="flex max-h-[92dvh] flex-col">
    <header class="flex items-center justify-between gap-3 border-b border-line py-2.5 pr-3 pl-5">
      <h2>{title}</h2>
      <button
        class="icon-btn"
        aria-label={t('close')}
        onclick={(e) => e.currentTarget.closest('dialog')?.close()}
      >
        <X size={20} />
      </button>
    </header>
    <div class="grid gap-4 overflow-y-auto p-5">{@render children()}</div>
    {#if footer}
      <footer class="flex flex-wrap justify-end gap-2 border-t border-line px-5 py-3">
        {@render footer()}
      </footer>
    {/if}
  </div>
</dialog>
