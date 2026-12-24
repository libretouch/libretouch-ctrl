<script lang="ts">
  import { clock } from './api';
  import { positionAt } from './progress';
  import type { Playback } from './types';

  let { playback, length }: { playback: Playback; length: number } = $props();

  // The device only tells when playback moves other than by going on.
  let now = $state(performance.now());
  let told = $state(performance.now());
  $effect.pre(() => {
    void playback;
    told = now = performance.now();
  });
  $effect(() => {
    if (playback.status !== 'playing') return;
    const timer = setInterval(() => (now = performance.now()), 500);
    return () => clearInterval(timer);
  });
  const position = $derived(positionAt(playback, length, now - told));
</script>

<div
  class="track"
  role="progressbar"
  aria-label="Position"
  aria-valuemin="0"
  aria-valuemax={Math.round(length / 1000)}
  aria-valuenow={Math.round(position / 1000)}
  aria-valuetext="{clock(position)} of {clock(length)}"
>
  <div class="done" style:width="{(position / length) * 100}%"></div>
</div>
<div class="row spread muted times">
  <span>{clock(position)}</span>
  <span>{clock(length)}</span>
</div>

<style>
  .track {
    height: 4px;
    margin-top: 0.8rem;
    border-radius: 2px;
    background: var(--line);
    overflow: hidden;
  }

  .done {
    height: 100%;
    background: var(--accent);
  }

  .times {
    margin-top: 0.3rem;
    font-size: 0.85rem;
    font-variant-numeric: tabular-nums;
  }
</style>
