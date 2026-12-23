<script lang="ts">
  import { api } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { describe, notice } from '../lib/notice.svelte';
  import type { Item, Source } from '../lib/types';

  const sources = $derived(live.resources.sources ?? []);

  let open = $state<Source | null>(null);
  let trail = $state<{ title: string; path: string }[]>([]);
  let items = $state<Item[]>([]);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let query = $state('');
  let saving = $state<Item | null>(null);

  async function load(action: () => Promise<Item[]>) {
    loading = true;
    error = null;
    try {
      items = await action();
    } catch (failure) {
      error = describe(failure);
      items = [];
    } finally {
      loading = false;
    }
  }

  function enter(source: Source) {
    open = source;
    trail = [];
    query = '';
    void load(() => api.browse(source.id));
  }

  function descend(item: Item) {
    if (!open || item.container_path === null) return;
    trail = [...trail, { title: item.title, path: item.container_path }];
    const id = open.id;
    void load(() => api.browse(id, item.container_path ?? ''));
  }

  function back() {
    if (!open) return;
    if (trail.length === 0) {
      open = null;
      return;
    }
    trail = trail.slice(0, -1);
    const id = open.id;
    const path = trail.at(-1)?.path ?? '';
    void load(() => api.browse(id, path));
  }

  function search(event: SubmitEvent) {
    event.preventDefault();
    if (!open || !query.trim()) return;
    const id = open.id;
    const text = query.trim();
    trail = [{ title: `“${text}”`, path: '' }];
    void load(() => api.search(id, text));
  }

  async function save(item: Item, slot: number) {
    if (!open || !item.id) return;
    const source = open.id;
    saving = null;
    await notice.run(async () => {
      await api.assignPreset(slot, {
        source_id: source,
        item_id: item.id ?? '',
        title: item.title,
        subtitle: item.subtitle,
      });
      notice.show(`Saved as preset ${slot}`);
    });
  }
</script>

{#if open}
  <section class="card stack">
    <div class="row">
      <button onclick={back}>‹ Back</button>
      <h2 class="grow ellipsis">{trail.at(-1)?.title ?? open.name}</h2>
    </div>
    {#if open.searchable}
      <form class="row" onsubmit={search}>
        <input type="search" placeholder="Search {open.name}" bind:value={query} />
        <button type="submit">Search</button>
      </form>
    {/if}
    {#if loading}
      <p class="muted">Loading…</p>
    {:else if error}
      <p class="error">{error}</p>
    {:else if items.length === 0}
      <p class="muted">Nothing here.</p>
    {:else}
      <ul class="list">
        {#each items as item, index (index)}
          <li>
            {#if item.artwork_url}<img class="thumb" src={item.artwork_url} alt="" />{/if}
            <button class="link grow" onclick={() => (item.container_path !== null ? descend(item) : item.id && open && notice.run(() => api.play(open!.id, item.id!)))}>
              <span class="ellipsis">{item.title}</span>
              {#if item.subtitle}<span class="muted ellipsis">{item.subtitle}</span>{/if}
            </button>
            {#if item.id}
              {#if item.container_path !== null}
                <button aria-label="Play {item.title}" onclick={() => open && notice.run(() => api.play(open!.id, item.id!))}>▶</button>
              {/if}
              <button aria-label="Save {item.title} as a preset" onclick={() => (saving = saving === item ? null : item)}>☆</button>
            {/if}
          </li>
          {#if saving === item}
            <li class="slots">
              <span class="muted">Preset:</span>
              {#each [1, 2, 3, 4, 5, 6] as slot (slot)}
                <button onclick={() => save(item, slot)}>{slot}</button>
              {/each}
            </li>
          {/if}
        {/each}
      </ul>
    {/if}
  </section>
{:else}
  <section class="card">
    <h2>Sources</h2>
    {#if sources.length === 0}
      <p class="muted">No sources.</p>
    {/if}
    <ul class="list">
      {#each sources as source (source.id)}
        <li>
          <span class="grow ellipsis">{source.name}</span>
          {#if source.active}<span class="muted">playing</span>{/if}
          {#if source.browsable || source.searchable}
            <button onclick={() => enter(source)}>Browse</button>
          {/if}
          <button
            class={{ primary: !source.active }}
            disabled={source.active}
            onclick={() => notice.run(() => api.activateSource(source.id))}
          >Select</button>
        </li>
      {/each}
    </ul>
  </section>
{/if}

<style>
  .thumb {
    width: 40px;
    height: 40px;
    object-fit: cover;
    border-radius: 6px;
  }

  button.link {
    border: none;
    background: none;
    text-align: left;
    padding: 0.25rem 0;
    display: flex;
    flex-direction: column;
    border-radius: 0;
  }

  .slots {
    flex-wrap: wrap;
  }

  .slots button {
    min-width: 44px;
  }
</style>
