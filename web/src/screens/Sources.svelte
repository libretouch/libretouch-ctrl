<script lang="ts">
  import Cover from '../lib/Cover.svelte';
  import Icon, { sourceIcon } from '../lib/Icon.svelte';
  import PresetSlots from '../lib/PresetSlots.svelte';
  import { api } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { describe, notice } from '../lib/notice.svelte';
  import type { Item, Source } from '../lib/types';

  type Place = { title: string; path: string; writable: boolean };

  const sources = $derived(live.resources.sources ?? []);

  let open = $state<Source | null>(null);
  let trail = $state<Place[]>([]);
  let items = $state<Item[]>([]);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let query = $state('');
  // The one item whose presets or edit form are open.
  let picked = $state<{ item: Item; form: 'preset' | 'edit' } | null>(null);
  let starting = $state<Item | null>(null);
  let title = $state('');
  let url = $state('');
  let adding = $state(false);
  // The source's own list to save into, learned from its top level.
  let list = $state<Place | null>(null);
  let request = 0;

  const here = $derived(trail.at(-1) ?? null);

  // A source that was not there when it was chosen. The speaker connects to
  // it first, and lets go of it again if that fails.
  let awaited: { id: string; name: string; taken: boolean } | null = null;

  async function select(source: Source) {
    awaited = source.connected ? null : { id: source.id, name: source.name, taken: false };
    await notice.run(() => api.activateSource(source.id));
  }

  $effect(() => {
    const source = sources.find((candidate) => candidate.id === awaited?.id);
    if (!awaited || !source) return;
    if (source.connected) awaited = null;
    else if (source.active) awaited.taken = true;
    else if (awaited.taken) {
      if (!sources.some((other) => other.active)) {
        notice.show(`Could not connect to ${awaited.name}. Is it nearby, with Bluetooth on?`);
      }
      awaited = null;
    }
  });

  async function load(action: () => Promise<Item[]>) {
    const current = ++request;
    loading = true;
    error = null;
    picked = null;
    adding = false;
    try {
      const found = await action();
      // A slow answer must not replace what was opened since.
      if (current === request) items = found;
    } catch (failure) {
      if (current !== request) return;
      error = describe(failure);
      items = [];
    } finally {
      if (current === request) loading = false;
    }
  }

  function enter(source: Source) {
    open = source;
    trail = [];
    query = '';
    list = null;
    void load(async () => {
      const top = await api.browse(source.id);
      const own = top.find((item) => item.writable && item.container_path !== null);
      if (own) list = { title: own.title, path: own.container_path ?? '', writable: true };
      return top;
    });
  }

  function descend(item: Item) {
    if (!open || item.container_path === null) return;
    trail = [
      ...trail,
      { title: item.title, path: item.container_path, writable: item.writable },
    ];
    reload();
  }

  function reload() {
    if (!open) return;
    const id = open.id;
    const path = here?.path ?? '';
    void load(() => api.browse(id, path));
  }

  function back() {
    if (!open) return;
    if (trail.length === 0) {
      open = null;
      return;
    }
    trail = trail.slice(0, -1);
    reload();
  }

  function search(event: SubmitEvent) {
    event.preventDefault();
    if (!open || !query.trim()) return;
    const id = open.id;
    const text = query.trim();
    trail = [{ title: `“${text}”`, path: '', writable: false }];
    void load(() => api.search(id, text));
  }

  async function play(item: Item) {
    if (!open || !item.id || starting) return;
    const source = open.id;
    const id = item.id;
    starting = item;
    await notice.run(() => api.play(source, id));
    starting = null;
  }

  function pick(item: Item, form: 'preset' | 'edit') {
    const same = picked?.item === item && picked.form === form;
    picked = same ? null : { item, form };
    adding = false;
    title = item.title;
    url = item.url ?? '';
  }

  async function keep(item: Item) {
    if (!open || !list || !item.id) return;
    const { id } = open;
    const { path, title: name } = list;
    const item_id = item.id;
    await notice.run(async () => {
      await api.saveItem(id, path, item_id);
      notice.show(`Added to ${name}`);
    });
  }

  async function edited(action: (source: string, path: string) => Promise<unknown>) {
    if (!open || !here) return;
    const source = open.id;
    const path = here.path;
    await notice.run(async () => {
      await action(source, path);
      reload();
    });
  }

  function add(event: SubmitEvent) {
    event.preventDefault();
    void edited((source, path) => api.addItem(source, path, title.trim(), url.trim()));
  }

  function change(event: SubmitEvent, item: Item) {
    event.preventDefault();
    const change: { title?: string; url?: string } = {};
    if (title.trim() !== item.title) change.title = title.trim();
    if (url.trim() !== item.url) change.url = url.trim();
    void edited((source, path) => api.updateItem(source, path, item.id ?? '', change));
  }

  function remove(item: Item) {
    void edited((source, path) => api.removeItem(source, path, item.id ?? ''));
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
    {:else}
      {#if items.length === 0}
        <p class="muted">
          {#if here?.writable}
            Nothing here yet. Tap <Icon name="add" /> next to something you find, or add an address.
          {:else}
            Nothing here.
          {/if}
        </p>
      {/if}
      <ul class="list">
        {#each items as item, index (index)}
          <li>
            <Cover src={item.artwork_url} small />
            <button
              class="link grow"
              onclick={() => (item.container_path !== null ? descend(item) : play(item))}
            >
              <span class="ellipsis">{item.title}</span>
              {#if starting === item}
                <span class="muted ellipsis">Connecting…</span>
              {:else if item.subtitle}
                <span class="muted ellipsis">{item.subtitle}</span>
              {/if}
            </button>
            {#if item.id}
              {#if item.container_path !== null}
                <button aria-label="Play {item.title}" onclick={() => play(item)}><Icon name="play" /></button>
              {/if}
              {#if here?.writable && item.writable}
                <button aria-label="Edit {item.title}" onclick={() => pick(item, 'edit')}><Icon name="edit" /></button>
              {:else if list && !here?.writable}
                <button aria-label="Add {item.title} to {list.title}" onclick={() => keep(item)}><Icon name="add" /></button>
              {/if}
              <button aria-label="Save {item.title} as a preset" onclick={() => pick(item, 'preset')}><Icon name="star" /></button>
            {/if}
          </li>
          {#if picked?.item === item && picked.form === 'preset' && item.id}
            <li>
              <PresetSlots
                source={open.id}
                item={item.id}
                title={item.title}
                subtitle={item.subtitle}
                artwork={item.artwork_url}
                onsaved={() => (picked = null)}
              />
            </li>
          {:else if picked?.item === item}
            <li>
              <form class="grow stack" onsubmit={(event) => change(event, item)}>
                {@render fields()}
                <div class="row">
                  <button class="primary" type="submit">Save</button>
                  <button class="danger" type="button" onclick={() => remove(item)}>Remove</button>
                </div>
              </form>
            </li>
          {/if}
        {/each}
      </ul>
      {#if here?.writable}
        {#if adding}
          <form class="stack" onsubmit={add}>
            {@render fields()}
            <div class="row">
              <button class="primary" type="submit">Add</button>
              <button type="button" onclick={() => (adding = false)}>Cancel</button>
            </div>
          </form>
        {:else}
          <button
            onclick={() => {
              picked = null;
              title = '';
              url = '';
              adding = true;
            }}>Add an address…</button
          >
        {/if}
      {/if}
    {/if}
  </section>
{:else}
  <section class="card">
    <h2>Sources</h2>
    {#if sources.length === 0}
      <p class="muted">No sources.</p>
    {/if}
    <ul class="list sources">
      {#each sources as source (source.id)}
        <li class={{ active: source.active }}>
          <button
            class="source grow"
            aria-current={source.active ? 'true' : undefined}
            onclick={() => source.active || select(source)}
          >
            <Icon name={sourceIcon(source.icon)} />
            <span class="name">
              <span class="ellipsis">{source.name}</span>
              {#if !source.connected}
                <span class="state ellipsis">{source.active ? 'Connecting…' : 'Not connected'}</span>
              {/if}
            </span>
          </button>
          {#if source.browsable || source.searchable}
            <button aria-label="Browse {source.name}" onclick={() => enter(source)}>Browse</button>
          {/if}
        </li>
      {/each}
    </ul>
  </section>
{/if}

{#snippet fields()}
  <label class="stack">
    <span class="muted">Name</span>
    <input type="text" bind:value={title} maxlength="100" required />
  </label>
  <label class="stack">
    <span class="muted">Stream address</span>
    <input type="url" bind:value={url} placeholder="https://…" maxlength="2048" required />
  </label>
{/snippet}

<style>
  button.link {
    border: none;
    background: none;
    text-align: left;
    padding: 0.25rem 0;
    display: flex;
    flex-direction: column;
    border-radius: 0;
  }

  /* The whole row is the button, out to the edges of the card. */
  .sources {
    margin: 0.5rem -0.5rem 0;
  }

  .sources li {
    padding: 0 0.5rem 0 0;
    border-bottom: none;
    border-radius: var(--radius);
  }

  .sources li.active {
    background: color-mix(in srgb, var(--accent) 22%, transparent);
  }

  .source {
    display: flex;
    align-items: center;
    gap: 0.75rem;
    min-width: 0;
    min-height: 3.5rem;
    padding: 0.5rem;
    border: none;
    background: none;
    text-align: left;
  }

  .active .source {
    font-weight: 600;
    cursor: default;
  }

  .name {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }

  .state {
    color: var(--muted);
    font-size: 0.85rem;
    font-weight: normal;
  }
</style>
