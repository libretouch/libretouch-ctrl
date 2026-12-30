<script lang="ts">
  // One line of text. What does not fit moves to its end and back; with
  // reduced motion it is cut off instead.
  let { text }: { text: string } = $props();

  /** Pixels a second, for the part that is out of sight. */
  const SPEED = 30;

  let outer = $state(0);
  let inner = $state(0);
  const hidden = $derived(Math.max(0, inner - outer));
  // A fifth of the time it rests at either end, see the keyframes.
  const seconds = $derived(Math.max(5, hidden / SPEED / 0.6));
</script>

<span class={['ticker', { moves: hidden > 1 }]} bind:clientWidth={outer}>
  {#key text}
    <span
      class="text"
      bind:offsetWidth={inner}
      style:--hidden="{-hidden}px"
      style:--time="{seconds}s">{text}</span
    >
  {/key}
</span>

<style>
  .ticker {
    display: block;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }

  .text {
    display: inline-block;
  }

  .moves .text {
    animation: there var(--time) ease-in-out infinite alternate;
  }

  @keyframes there {
    0%,
    20% {
      transform: none;
    }
    80%,
    100% {
      transform: translateX(var(--hidden));
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .moves .text {
      display: inline;
      animation: none;
    }
  }
</style>
