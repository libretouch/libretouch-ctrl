<script lang="ts">
  import Cover from '../lib/Cover.svelte';
  import Icon from '../lib/Icon.svelte';
  import { api } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { notice } from '../lib/notice.svelte';

  const presets = $derived(live.resources.presets ?? []);
</script>

<section class="card">
  <h2>Presets</h2>
  <ul class="list">
    {#each presets as preset (preset.slot)}
      <li>
        <span class="slot">{preset.slot}</span>
        {#if preset.availability === 'empty'}
          <span class="grow muted">Empty</span>
        {:else}
          <Cover src={preset.artwork_url} small />
          <div class="grow">
            <div class="ellipsis">{preset.title ?? preset.item_id}</div>
            <div class="muted ellipsis">
              {preset.availability === 'unavailable' ? 'Source not available' : (preset.subtitle ?? preset.source_id)}
            </div>
          </div>
          <button
            class="primary"
            disabled={preset.availability !== 'available'}
            onclick={() => notice.run(() => api.activatePreset(preset.slot))}
          >Play</button>
          <button
            class="danger"
            aria-label="Clear preset {preset.slot}"
            onclick={() => notice.run(() => api.clearPreset(preset.slot))}
          ><Icon name="remove" /></button>
        {/if}
      </li>
    {/each}
  </ul>
  <p class="muted hint">To save a preset, tap <Icon name="star" /> under what is playing, or next to an item in a source's list.</p>
</section>

<style>
  .slot {
    width: 2rem;
    height: 2rem;
    display: grid;
    place-items: center;
    border-radius: 50%;
    border: 1px solid var(--line);
    font-weight: 600;
    flex: none;
  }

  .hint {
    margin: 0.75rem 0 0;
  }
</style>
