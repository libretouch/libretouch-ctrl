<script lang="ts">
  import { api, clock } from './api';
  import { notice } from './notice.svelte';
  import { positionAt } from './progress';
  import type { Playback } from './types';

  let {
    playback,
    length,
    seekable,
  }: { playback: Playback; length: number; seekable: boolean } = $props();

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
  // Where the thumb is held, and then where the device was told to go, until
  // it says that it is there.
  let held = $state<number | null>(null);
  let sent = 0;
  const position = $derived(
    Math.min(held ?? positionAt(playback, length, now - told), length),
  );

  async function seek() {
    if (held === null) return;
    const number = ++sent;
    const before = playback;
    await notice.run(() => api.seek(Math.round(held ?? 0)));
    for (let wait = 0; playback === before && wait < 20; wait++) {
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
    if (number === sent) held = null;
  }
</script>

{#if seekable}
  <input
    type="range"
    aria-label="Position"
    aria-valuetext="{clock(position)} of {clock(length)}"
    min="0"
    max={length}
    step="1000"
    value={position}
    oninput={(event) => {
      sent++;
      held = Number(event.currentTarget.value);
    }}
    onchange={seek}
  />
{:else}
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
{/if}
<div class="row spread muted times">
  <span>{clock(position)}</span>
  <span>{clock(length)}</span>
</div>

<style>
  input {
    display: block;
    margin: 0.8rem 0 0;
  }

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
