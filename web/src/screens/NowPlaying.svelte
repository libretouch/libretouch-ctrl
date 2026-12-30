<script lang="ts">
  import Cover from '../lib/Cover.svelte';
  import Icon, { sourceIcon } from '../lib/Icon.svelte';
  import PresetSlots from '../lib/PresetSlots.svelte';
  import Progress from '../lib/Progress.svelte';
  import Ticker from '../lib/Ticker.svelte';
  import { api } from '../lib/api';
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
  const station = $derived(playback?.track.station ?? null);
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
  <div class="screen">
    <section class="card stack now">
      <div class="stage">
        <span class="blank"><Icon name={sourceIcon(source?.icon ?? null)} /></span>
        <Cover src={playback?.track.artwork_url} large />
      </div>
      <div class="row about">
        <div class="grow">
          <p class="muted"><Ticker text={station ?? (sourceName || 'No source')} /></p>
          <h2 class="title"><Ticker text={playback?.track.title ?? 'Nothing playing'} /></h2>
          {#if playback?.track.artist}<p><Ticker text={playback.track.artist} /></p>{/if}
          {#if playback?.track.album}<p class="muted"><Ticker text={playback.track.album} /></p>{/if}
        </div>
        {#if source && item}
          <button
            class={['icon', 'star', { chosen: choosing }]}
            aria-label="Save as preset"
            title="Save as preset"
            aria-expanded={choosing}
            onclick={() => (choosing = !choosing)}
          ><Icon name="star" /></button>
        {/if}
      </div>
      <div class="row transport">
        <button class={['icon', { absent: !source?.can_previous }]} aria-label="Previous" onclick={() => notice.run(() => api.transport('previous'))}><Icon name="previous" /></button>
        <button
          class="icon primary"
          aria-label={playing ? 'Pause' : 'Play'}
          onclick={() => notice.run(() => api.transport(playing ? 'pause' : 'play'))}
        ><Icon name={playing ? 'pause' : 'play'} /></button>
        <button class={['icon', { absent: !source?.can_next }]} aria-label="Next" onclick={() => notice.run(() => api.transport('next'))}><Icon name="next" /></button>
      </div>
      <div class="progress">
        {#if playback?.track.duration_ms && playback.position_ms !== null}
          <Progress
            {playback}
            length={playback.track.duration_ms}
            seekable={(source?.can_seek ?? false) && playback.status !== 'stopped'}
          />
        {:else if playback?.status === 'buffering'}
          <p class="muted">Connecting…</p>
        {:else if playback?.track.live && playback.status !== 'stopped'}
          <p class="muted">Live</p>
        {/if}
      </div>
      {#if source && item && choosing}
        <PresetSlots
          source={source.id}
          {item}
          title={station ?? playback?.track.title ?? null}
          subtitle={station ? null : (playback?.track.artist ?? null)}
          artwork={station ? null : (playback?.track.artwork_url ?? null)}
          onsaved={() => (choosing = false)}
        />
      {/if}
    </section>

    <section class="card">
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
        <span class="muted level">{volume?.muted ? 'muted' : `${shown}%`}</span>
      </div>
    </section>
  </div>
{/if}

<style>
  /* As high as the window leaves, with the browser's bars showing. The cover
     takes what the rest does not need, so that nothing has to be scrolled. */
  .screen {
    display: flex;
    flex-direction: column;
    min-height: min(100svh - var(--frame), 44rem);
  }

  .now {
    flex: 1;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  /* The cover. Between two tracks there is none, and less text, for a moment:
     everything keeps its place then. */
  .stage {
    position: relative;
    flex: 1 1 7rem;
    min-height: 7rem;
    margin: -1rem -1rem 0;
  }

  /* Instead of a cover, but not for the moment between two tracks. */
  .blank {
    position: absolute;
    inset: 0;
    display: grid;
    place-items: center;
    font-size: 5rem;
    color: var(--line);
    animation: appear 0.4s 2s backwards;
  }

  .stage:has(:global(.cover)) .blank {
    display: none;
  }

  @keyframes appear {
    from {
      opacity: 0;
    }
  }

  /* Above the cover, which reaches down behind it. Room for the source, the
     title, the artist and the album. */
  .about {
    position: relative;
    align-items: flex-start;
    line-height: 1.4;
    min-height: 6.5rem;
  }

  .progress {
    position: relative;
    height: 3.6rem;
  }

  .progress p {
    text-align: center;
  }

  .star.chosen {
    color: var(--accent);
  }

  .level {
    min-width: 3.4em;
    text-align: right;
    font-variant-numeric: tabular-nums;
  }

  .screen > :last-child {
    margin-bottom: 0;
  }

  .title {
    font-size: 1.3rem;
    margin: 0.2rem 0;
  }

  /* Keeps its place, so that the play button stays in the middle. */
  .absent {
    visibility: hidden;
  }

  .transport {
    position: relative;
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
