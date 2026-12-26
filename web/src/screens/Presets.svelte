<script lang="ts">
  import Cover from '../lib/Cover.svelte';
  import Icon from '../lib/Icon.svelte';
  import { api } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { notice } from '../lib/notice.svelte';
  import { swapped } from '../lib/presets';
  import type { Preset } from '../lib/types';

  const presets = $derived(live.resources.presets ?? []);

  const tiles = $derived(
    presets.map((preset) => {
      const empty = preset.availability === 'empty';
      return { preset, empty, title: empty ? 'Empty' : (preset.title ?? preset.item_id) };
    }),
  );

  let editing = $state(false);
  // To swap two presets, drag one onto the other, or tap both in turn.
  let picked = $state<number | null>(null);
  let drag = $state<{
    slot: number;
    x: number;
    y: number;
    dx: number;
    dy: number;
    moving: boolean;
    over: number | null;
  } | null>(null);
  const moved = $derived(drag?.moving ? drag.slot : null);
  // A click follows the end of a drag.
  let dragged = false;

  function toggle() {
    editing = !editing;
    picked = null;
    drag = null;
  }

  async function swap(one: number, other: number) {
    picked = null;
    const before = live.resources.presets;
    if (!before) return;
    // Shown at once; the speaker's answer comes as an event.
    live.resources.presets = swapped(before, one, other);
    await notice.run(async () => {
      try {
        await api.swapPresets(one, other);
      } catch (error) {
        live.resources.presets = before;
        throw error;
      }
    });
  }

  function tap(preset: Preset) {
    if (!editing) {
      void notice.run(() => api.activatePreset(preset.slot));
    } else if (dragged) {
      dragged = false;
    } else if (picked === null) {
      if (preset.availability !== 'empty') picked = preset.slot;
    } else if (picked === preset.slot) {
      picked = null;
    } else {
      void swap(picked, preset.slot);
    }
  }

  function press(event: PointerEvent, preset: Preset) {
    dragged = false;
    if (!editing || !event.isPrimary || event.button !== 0 || preset.availability === 'empty') return;
    const { clientX: x, clientY: y } = event;
    drag = { slot: preset.slot, x, y, dx: 0, dy: 0, moving: false, over: null };
  }

  function move(event: PointerEvent) {
    if (!drag || !event.isPrimary) return;
    drag.dx = event.clientX - drag.x;
    drag.dy = event.clientY - drag.y;
    if (!drag.moving) {
      if (Math.hypot(drag.dx, drag.dy) < 8) return;
      drag.moving = true;
      picked = null;
    }
    // The one that is being dragged is not in the way: it takes no events.
    const below = document.elementFromPoint(event.clientX, event.clientY)?.closest('[data-slot]');
    const slot = Number((below as HTMLElement | null)?.dataset.slot);
    drag.over = slot && slot !== drag.slot ? slot : null;
  }

  function release(event: PointerEvent) {
    if (!drag || !event.isPrimary) return;
    const { slot, moving, over } = drag;
    drag = null;
    dragged = moving;
    if (over !== null) void swap(slot, over);
  }
</script>

<svelte:window
  onpointermove={move}
  onpointerup={release}
  onpointercancel={() => (drag = null)}
/>

<section class="card">
  <div class="row spread head">
    <h2>Presets</h2>
    <button class={{ primary: editing }} aria-pressed={editing} onclick={toggle}>
      {#if editing}Done{:else}<Icon name="edit" /> Edit{/if}
    </button>
  </div>
  <ul class={['grid', { editing }]}>
    {#each tiles as { preset, empty, title } (preset.slot)}
      <li
        data-slot={preset.slot}
        class={{ moving: moved === preset.slot, target: drag?.over === preset.slot || picked === preset.slot }}
        style:transform={moved === preset.slot ? `translate(${drag?.dx}px, ${drag?.dy}px) scale(1.04)` : null}
      >
        <button
          class="tile"
          disabled={editing ? empty && picked === null : preset.availability !== 'available'}
          aria-label={`${editing ? 'Move' : 'Play'} preset ${preset.slot}: ${title}`}
          aria-pressed={editing ? picked === preset.slot : undefined}
          onpointerdown={(event) => press(event, preset)}
          oncontextmenu={(event) => editing && event.preventDefault()}
          onclick={() => tap(preset)}
        >
          <span class={['picture', { empty }]}>
            <!-- Under the picture, so there is something if it has none. -->
            <span class="muted">{preset.slot}</span>
            <Cover src={preset.artwork_url} fill />
          </span>
          <span class="name">
            <span class="slot">{preset.slot}</span>
            <span class={['ellipsis', { muted: empty }]}>{title}</span>
          </span>
          {#if preset.availability === 'unavailable'}
            <span class="muted note">Source not available</span>
          {/if}
        </button>
        {#if editing && !empty}
          <button
            class="icon danger delete"
            aria-label="Delete preset {preset.slot}: {title}"
            onclick={() => notice.run(() => api.clearPreset(preset.slot))}
          ><Icon name="remove" /></button>
        {/if}
      </li>
    {/each}
  </ul>
  <p class="muted hint">
    {#if editing}
      Drag a preset onto another to swap them, or tap one and then the other. The numbers are the keys on the speaker.
    {:else}
      To save a preset, tap <Icon name="star" /> under what is playing, or next to an item in a source's list.
    {/if}
  </p>
</section>

<style>
  .head {
    margin-bottom: 0.75rem;
  }

  h2 {
    margin: 0;
  }

  .grid {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 1rem;
  }

  li {
    position: relative;
  }

  li.moving {
    z-index: 1;
    pointer-events: none;
    opacity: 0.85;
  }

  .tile {
    display: block;
    width: 100%;
    padding: 0;
    border: none;
    border-radius: 12px;
    background: none;
    text-align: left;
    user-select: none;
    -webkit-user-select: none;
    -webkit-touch-callout: none;
  }

  /* A drag from the picture moves the preset, one from the name the page. */
  .editing .tile:not(:disabled) .picture:not(.empty) {
    touch-action: none;
    cursor: grab;
  }

  .tile:disabled {
    opacity: 1;
  }

  .tile:disabled .picture:not(.empty) {
    opacity: 0.5;
  }

  .picture {
    position: relative;
    display: grid;
    place-items: center;
    aspect-ratio: 1;
    overflow: hidden;
    border-radius: 12px;
    border: 1px solid var(--line);
    background: var(--bg);
    font-size: 2.5rem;
    font-weight: 600;
  }

  .picture.empty {
    border-style: dashed;
    background: none;
  }

  .target .picture {
    outline: 3px solid var(--accent);
    outline-offset: 2px;
  }

  .name {
    display: flex;
    align-items: baseline;
    gap: 0.4rem;
    padding: 0.4rem 0.1rem 0;
  }

  .slot {
    color: var(--muted);
    font-weight: 600;
  }

  .note {
    display: block;
    font-size: 0.85rem;
    padding: 0 0.1rem;
  }

  .delete {
    position: absolute;
    top: 0.4rem;
    right: 0.4rem;
    width: 44px;
    height: 44px;
    box-shadow: 0 1px 4px rgb(0 0 0 / 35%);
  }

  .hint {
    margin: 1rem 0 0;
  }
</style>
