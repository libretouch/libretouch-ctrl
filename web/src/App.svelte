<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from './lib/api';
  import Icon from './lib/Icon.svelte';
  import { live } from './lib/live.svelte';
  import { notice } from './lib/notice.svelte';
  import Connect from './screens/Connect.svelte';
  import NowPlaying from './screens/NowPlaying.svelte';
  import Sources from './screens/Sources.svelte';
  import Presets from './screens/Presets.svelte';
  import Settings from './screens/Settings.svelte';

  const screens = [
    { hash: '#/', label: 'Playing' },
    { hash: '#/sources', label: 'Sources' },
    { hash: '#/presets', label: 'Presets' },
    { hash: '#/settings', label: 'Settings' },
  ] as const;

  let hash = $state(location.hash || '#/');

  onMount(() => {
    const update = () => (hash = location.hash || '#/');
    window.addEventListener('hashchange', update);
    void live.start();
    // Back from another app, from the back/forward cache, or from no network.
    const wake = () => {
      if (document.visibilityState === 'visible') live.refresh();
    };
    document.addEventListener('visibilitychange', wake);
    window.addEventListener('pageshow', wake);
    window.addEventListener('online', wake);
    return () => {
      document.removeEventListener('visibilitychange', wake);
      window.removeEventListener('pageshow', wake);
      window.removeEventListener('online', wake);
      window.removeEventListener('hashchange', update);
      live.stop();
    };
  });

  const name = $derived(live.resources.device?.name || 'libretouch');
  const mode = $derived(live.resources.power?.mode);
</script>

<svelte:head>
  <title>{name}</title>
</svelte:head>

{#if live.connection === 'checking'}
  <main class="center muted">Connecting…</main>
{:else if live.connection === 'unauthenticated'}
  <Connect onconnected={() => void live.start()} />
{:else}
  <header class="row spread">
    <h1 class="ellipsis grow">{name}</h1>
    {#if live.connection === 'offline'}
      <span class="muted">offline</span>
    {/if}
    <button
      class={['icon', 'power', { on: mode === 'active' }]}
      aria-label={mode === 'standby' ? 'Switch on' : 'Standby'}
      title={mode === 'standby' ? 'Switch on' : 'Standby'}
      disabled={live.connection === 'offline' || !mode || mode === 'starting'}
      onclick={() => notice.run(() => api.setPower(mode === 'standby' ? 'active' : 'standby'))}
    >
      <Icon name="power" />
    </button>
  </header>
  <main>
    {#if hash === '#/sources'}
      <Sources />
    {:else if hash === '#/presets'}
      <Presets />
    {:else if hash === '#/settings'}
      <Settings />
    {:else}
      <NowPlaying />
    {/if}
  </main>
  <nav>
    {#each screens as screen (screen.hash)}
      <a href={screen.hash} class={{ current: hash === screen.hash }}>{screen.label}</a>
    {/each}
  </nav>
{/if}

{#if notice.text}
  <div class="notice" role="status">{notice.text}</div>
{/if}

<style>
  header {
    padding: 1rem 1rem 0.5rem;
    max-width: 40rem;
    margin: 0 auto;
  }

  header h1 {
    font-size: 1.4rem;
  }

  .power {
    flex: none;
    color: var(--muted);
  }

  .power.on {
    color: var(--accent);
  }

  main {
    padding: 0.5rem 1rem 6rem;
    max-width: 40rem;
    margin: 0 auto;
  }

  .center {
    display: grid;
    place-items: center;
    min-height: 60vh;
  }

  nav {
    position: fixed;
    bottom: 0;
    left: 0;
    right: 0;
    display: flex;
    justify-content: space-around;
    background: var(--card);
    border-top: 1px solid var(--line);
    /* No safe-area-inset-bottom: without viewport-fit=cover the page ends above
       the system's bar already, and Firefox on Android reports it anyway. */
    padding: 0.25rem 0;
  }

  nav a {
    flex: 1;
    text-align: center;
    padding: 0.8rem 0;
    color: var(--muted);
    text-decoration: none;
    font-weight: 500;
  }

  nav a.current {
    color: var(--accent);
  }

  .notice {
    position: fixed;
    left: 1rem;
    right: 1rem;
    bottom: 5rem;
    max-width: 38rem;
    margin: 0 auto;
    background: var(--text);
    color: var(--bg);
    border-radius: 10px;
    padding: 0.75rem 1rem;
  }
</style>
