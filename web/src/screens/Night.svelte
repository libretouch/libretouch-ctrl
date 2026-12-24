<script lang="ts">
  import { api } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { notice } from '../lib/notice.svelte';
  import type { Night } from '../lib/types';

  const saved = $derived(live.resources.night);
  const volume = $derived(live.resources.volume);

  // What a slider shows until the speaker has it.
  let sliding = $state<Partial<Night>>({});
  const night = $derived(saved && { ...saved, ...sliding });
  let timer: ReturnType<typeof setTimeout> | null = null;

  const fades = $derived(
    [...new Set([1, 2, 5, 10, 15, 30, 60, night?.fade_min ?? 5])].sort((a, b) => a - b),
  );

  const level = $derived(volume?.level || 50);

  // The speaker does not know where it is; this browser does.
  function save(change: Partial<Night>) {
    const time_zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
    return notice.run(() => api.setNight({ ...change, time_zone }));
  }

  function slide(change: Partial<Night>) {
    sliding = { ...sliding, ...change };
    if (timer) clearTimeout(timer);
    timer = setTimeout(async () => {
      const sent = sliding;
      await save(sent);
      if (sliding === sent) sliding = {};
    }, 250);
  }

  // A field that is being cleared has no value to save.
  function setTime(name: 'start' | 'end', event: Event) {
    const { value } = event.currentTarget as HTMLInputElement;
    if (value) void save({ [name]: value });
  }
</script>

<section class="card stack">
  <label class="row spread">
    <h2>Night mode</h2>
    <input
      type="checkbox"
      disabled={!night}
      checked={night?.enabled}
      onchange={(event) => save({ enabled: event.currentTarget.checked })}
    />
  </label>
  {#if night?.enabled}
    <div class="row spread">
      <label class="row">
        From
        <input type="time" value={night.start} onchange={(event) => setTime('start', event)} />
      </label>
      <label class="row">
        to
        <input type="time" value={night.end} onchange={(event) => setTime('end', event)} />
      </label>
    </div>
    <label class="row spread">
      <span>Fade in and out over</span>
      <select
        value={night.fade_min}
        onchange={(event) => save({ fade_min: Number(event.currentTarget.value) })}
      >
        {#each fades as minutes (minutes)}
          <option value={minutes}>{minutes === 1 ? '1 minute' : `${minutes} minutes`}</option>
        {/each}
      </select>
    </label>
    <label>
      <span class="row spread">
        <span>Display brightness</span><span class="muted">{night.brightness} %</span>
      </span>
      <input
        type="range"
        min="5"
        max="100"
        step="5"
        value={night.brightness}
        oninput={(event) => slide({ brightness: Number(event.currentTarget.value) })}
      />
    </label>
    <label>
      <span class="row spread">
        <span>Loudness</span><span class="muted">{night.volume} %</span>
      </span>
      <input
        type="range"
        min="10"
        max="100"
        step="5"
        value={night.volume}
        oninput={(event) => slide({ volume: Number(event.currentTarget.value) })}
      />
    </label>
    <p class="muted">
      Volume {level} then sounds like {Math.round((level * night.volume) / 100)} by day.
    </p>
  {:else}
    <p class="muted">Dims the display and makes the speaker quieter at night.</p>
  {/if}
</section>

<style>
  input[type='time'] {
    font: inherit;
    padding: 0.4rem 0.6rem;
    border-radius: 10px;
    border: 1px solid var(--line);
    background: var(--bg);
    color: inherit;
  }

  input[type='checkbox'] {
    width: 1.4rem;
    height: 1.4rem;
    accent-color: var(--accent);
  }

  p {
    margin: 0;
  }
</style>
