<script lang="ts">
  import Icon from '../lib/Icon.svelte';
  import PresetSlots from '../lib/PresetSlots.svelte';
  import { api, clock } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { notice } from '../lib/notice.svelte';

  const playback = $derived(live.resources.playback);
  const volume = $derived(live.resources.volume);
  const power = $derived(live.resources.power);
  const sources = $derived(live.resources.sources ?? []);
  const source = $derived(sources.find((source) => source.id === playback?.source));
  const sourceName = $derived(source?.name ?? playback?.source ?? '');
  // Only what a source lists can be started again, so only that can be a preset.
  const item = $derived(source?.browsable ? (playback?.track.id ?? null) : null);
  let choosing = $state(false);
  const playing = $derived(
    playback?.status === 'playing' || playback?.status === 'buffering',
  );

  // The slider moves at once; the request follows, at most every 150 ms.
  let level = $state<number | null>(null);
  let sendTimer: ReturnType<typeof setTimeout> | null = null;
  const shown = $derived(level ?? volume?.level ?? 0);

  function slide(event: Event) {
    level = Number((event.currentTarget as HTMLInputElement).value);
    if (sendTimer) return;
    sendTimer = setTimeout(async () => {
      sendTimer = null;
      const target = level;
      if (target === null) return;
      await notice.run(() => api.setVolume({ level: target }));
      if (level === target) level = null;
    }, 150);
  }
</script>

{#if power?.mode === 'standby'}
  <section class="card stack standby">
    <p class="muted">The speaker is in standby.</p>
    <button class="primary" onclick={() => notice.run(() => api.setPower('active'))}>
      Switch on
    </button>
  </section>
{:else}
  <section class="card stack">
    {#if playback?.track.artwork_url}
      <img class="artwork" src={playback.track.artwork_url} alt="" referrerpolicy="no-referrer" />
    {/if}
    <div>
      <p class="muted ellipsis">{sourceName || 'No source'}</p>
      <h2 class="title">{playback?.track.title ?? 'Nothing playing'}</h2>
      {#if playback?.track.artist}<p class="ellipsis">{playback.track.artist}</p>{/if}
      {#if playback?.track.album}<p class="muted ellipsis">{playback.track.album}</p>{/if}
      {#if playback?.track.duration_ms && playback.position_ms !== null}
        <p class="muted">
          {clock(playback.position_ms)} / {clock(playback.track.duration_ms)}
        </p>
      {:else if playback?.status === 'buffering'}
        <p class="muted">Connecting…</p>
      {:else if playback?.track.live && playback.status !== 'stopped'}
        <p class="muted">Live</p>
      {/if}
    </div>
    <div class="row transport">
      <button class="icon" aria-label="Previous" onclick={() => notice.run(() => api.transport('previous'))}><Icon name="previous" /></button>
      <button
        class="icon primary"
        aria-label={playing ? 'Pause' : 'Play'}
        onclick={() => notice.run(() => api.transport(playing ? 'pause' : 'play'))}
      ><Icon name={playing ? 'pause' : 'play'} /></button>
      <button class="icon" aria-label="Next" onclick={() => notice.run(() => api.transport('next'))}><Icon name="next" /></button>
    </div>
    {#if source && item}
      <button aria-expanded={choosing} onclick={() => (choosing = !choosing)}>
        <Icon name="star" /> Save as preset
      </button>
      {#if choosing}
        <PresetSlots
          source={source.id}
          {item}
          title={playback?.track.title ?? null}
          subtitle={playback?.track.artist ?? null}
          onsaved={() => (choosing = false)}
        />
      {/if}
    {/if}
  </section>

  <section class="card stack">
    <div class="row spread">
      <h2>Volume</h2>
      <span class="muted">{volume?.muted ? 'muted' : `${shown}%`}</span>
    </div>
    <div class="row">
      <button
        class="icon"
        aria-label={volume?.muted ? 'Unmute' : 'Mute'}
        onclick={() => notice.run(() => api.setVolume({ muted: !volume?.muted }))}
      ><Icon name={volume?.muted ? 'muted' : 'volume'} /></button>
      <input
        class="grow"
        type="range"
        min="0"
        max="100"
        step="1"
        value={shown}
        oninput={slide}
        aria-label="Volume"
      />
    </div>
  </section>
{/if}

<style>
  .artwork {
    width: 100%;
    max-width: 18rem;
    aspect-ratio: 1;
    object-fit: cover;
    border-radius: 10px;
    display: block;
    margin: 0 auto;
  }

  .title {
    font-size: 1.3rem;
    margin: 0.2rem 0;
  }

  .transport {
    justify-content: center;
    gap: 1.5rem;
  }

  p {
    margin: 0;
  }

  .standby {
    text-align: center;
  }
</style>
