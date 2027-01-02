<script lang="ts">
  /** Moving bars, a sign that something is playing. */
  let { still = false, class: extra = '' }: { still?: boolean; class?: string } = $props()
</script>

<span class={['bars', extra, { still }]} aria-hidden="true"><i></i><i></i><i></i></span>

<style>
  .bars {
    display: inline-flex;
    align-items: flex-end;
    gap: 2px;
    width: 14px;
    height: 12px;
    flex: none;
  }
  i {
    flex: 1;
    height: 100%;
    border-radius: 1px;
    background: currentColor;
    transform-origin: bottom;
    animation: bounce 1.1s ease-in-out infinite alternate;
  }
  i:nth-child(2) {
    animation-duration: 0.8s;
    animation-delay: -0.5s;
  }
  i:nth-child(3) {
    animation-duration: 1.3s;
    animation-delay: -0.9s;
  }
  .still i {
    animation: none;
    transform: scaleY(0.25);
  }
  @keyframes bounce {
    from {
      transform: scaleY(0.25);
    }
    to {
      transform: scaleY(1);
    }
  }
</style>
