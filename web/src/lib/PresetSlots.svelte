<script lang="ts">
  // The six preset slots, to save one item to.
  import { api } from './api';
  import { live } from './live.svelte';
  import { notice } from './notice.svelte';

  interface Props {
    source: string;
    item: string;
    title: string | null;
    subtitle: string | null;
    artwork: string | null;
    onsaved: () => void;
  }
  const { source, item, title, subtitle, artwork, onsaved }: Props = $props();

  const presets = $derived(live.resources.presets ?? []);

  async function save(slot: number) {
    await notice.run(async () => {
      await api.assignPreset(slot, {
        source_id: source,
        item_id: item,
        title,
        subtitle,
        artwork_url: artwork,
      });
      notice.show(`Saved as preset ${slot}`);
      onsaved();
    });
  }
</script>

<div class="slots" role="group" aria-label="Save as preset">
  {#each presets as preset (preset.slot)}
    <button
      class={{ primary: preset.source_id === source && preset.item_id === item }}
      onclick={() => save(preset.slot)}
    >
      <span>{preset.slot}</span>
      <span class="name ellipsis">
        {preset.availability === 'empty' ? 'Empty' : (preset.title ?? preset.item_id)}
      </span>
    </button>
  {/each}
</div>

<style>
  .slots {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 0.5rem;
    width: 100%;
  }

  button {
    display: flex;
    flex-direction: column;
    align-items: center;
    border-radius: 10px;
    min-width: 0;
  }

  .name {
    max-width: 100%;
    font-size: 0.8rem;
  }
</style>
