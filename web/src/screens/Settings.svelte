<script lang="ts">
  import { api } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { describe, notice } from '../lib/notice.svelte';
  import type { Client } from '../lib/types';
  import NightCard from './Night.svelte';
  import WifiCard from './Wifi.svelte';

  const device = $derived(live.resources.device);
  const sound = $derived(live.resources.sound);
  const bluetooth = $derived(live.resources.bluetooth);
  const power = $derived(live.resources.power);

  // A time set elsewhere is offered too, so that it can be shown.
  const standbyTimes = $derived(
    [...new Set([300, 900, 1800, 3600, 7200, power?.standby_after_s || 900])]
      .sort((a, b) => a - b)
      .concat(0),
  );

  function after(seconds: number): string {
    if (seconds === 0) return 'Never';
    if (seconds === 3600) return 'After 1 hour';
    if (seconds % 3600 === 0) return `After ${seconds / 3600} hours`;
    return `After ${Math.round(seconds / 60)} minutes`;
  }

  let bass = $state<number | null>(null);
  const shownBass = $derived(bass ?? sound?.bass ?? 0);
  let bassTimer: ReturnType<typeof setTimeout> | null = null;

  function slideBass(event: Event) {
    bass = Number((event.currentTarget as HTMLInputElement).value);
    if (bassTimer) clearTimeout(bassTimer);
    bassTimer = setTimeout(async () => {
      const target = bass;
      if (target === null) return;
      await notice.run(() => api.setSound({ bass: target }));
      if (bass === target) bass = null;
    }, 150);
  }

  let editing = $state(false);
  let name = $state('');

  function edit() {
    name = device?.name ?? '';
    editing = true;
  }

  async function rename(event: SubmitEvent) {
    event.preventDefault();
    await notice.run(async () => {
      await api.rename(name.trim());
      editing = false;
    });
  }

  let clients = $state<Client[]>([]);
  let clientsError = $state<string | null>(null);

  async function loadClients() {
    try {
      clients = await api.clients();
      clientsError = null;
    } catch (failure) {
      clientsError = describe(failure);
    }
  }

  async function revoke(client: Client) {
    await notice.run(async () => {
      await api.revoke(client.id);
      if (client.current) {
        await live.start();
        return;
      }
      await loadClients();
    });
  }

  void loadClients();

  const date = (unix: number) => new Date(unix * 1000).toLocaleDateString();
</script>

<section class="card stack">
  <div class="row spread">
    <h2>Bass</h2>
    <span class="muted">{shownBass === 0 ? 'flat' : `${shownBass}`}</span>
  </div>
  <input
    type="range"
    min="-9"
    max="0"
    step="1"
    value={shownBass}
    oninput={slideBass}
    aria-label="Bass"
  />
  <div class="row spread muted scale"><span>less</span><span>flat</span></div>
</section>

<section class="card stack">
  <h2>Bluetooth</h2>
  {#if bluetooth?.pairing}
    <p>The speaker can be found by phones for one minute. Pick
      <strong>{device?.name || 'libretouch'}</strong> in your phone's Bluetooth settings.</p>
  {:else}
    <p class="muted">Let a new phone or tablet pair with the speaker.</p>
  {/if}
  <button
    disabled={bluetooth?.pairing}
    onclick={() => notice.run(() => api.openBluetoothPairing())}
  >Pair a new device</button>
  {#if bluetooth?.devices?.length}
    <h3>Stay connected in standby</h3>
    <p class="muted">Then pressing play on the phone wakes the speaker, but so can any
      other sound, such as a notification. Other devices are disconnected when the
      speaker goes to standby.</p>
    {#each bluetooth.devices as phone (phone.address)}
      <label class="row spread">
        <span>{phone.name || phone.address}</span>
        <input
          type="checkbox"
          checked={phone.stay_connected}
          onchange={(event) => {
            const stay = event.currentTarget.checked;
            void notice.run(() => api.setBluetoothStays(phone.address, stay));
          }}
        />
      </label>
    {/each}
  {/if}
</section>

<NightCard />

<WifiCard />

<section class="card stack">
  <h2>Speaker</h2>
  {#if editing}
    <form class="row" onsubmit={rename}>
      <input type="text" bind:value={name} maxlength="64" aria-label="Name" />
      <button type="submit" class="primary" disabled={!name.trim()}>Save</button>
      <button type="button" onclick={() => (editing = false)}>Cancel</button>
    </form>
  {:else}
    <div class="row spread">
      <span class="ellipsis">{device?.name || 'Unnamed'}</span>
      <button onclick={edit}>Rename</button>
    </div>
  {/if}
  <label class="row spread">
    <span>Standby without playback</span>
    <select
      class="after"
      disabled={!power}
      value={power?.standby_after_s}
      onchange={(event) =>
        notice.run(() => api.setStandbyAfter(Number(event.currentTarget.value)))}
    >
      {#each standbyTimes as seconds (seconds)}
        <option value={seconds}>{after(seconds)}</option>
      {/each}
    </select>
  </label>
  <p class="muted">
    {device?.product}{device?.variant ? ` (${device.variant})` : ''} · version {device?.version}
  </p>
  <p class="muted"><a href="{import.meta.env.BASE_URL}licenses.txt" target="_blank">Third-party licences</a></p>
</section>

<section class="card">
  <h2>Connected browsers and apps</h2>
  {#if clientsError}<p class="error">{clientsError}</p>{/if}
  <ul class="list">
    {#each clients as client (client.id)}
      <li>
        <div class="grow">
          <div class="ellipsis">{client.name}{client.current ? ' (this browser)' : ''}</div>
          <div class="muted">
            {client.kind === 'app' ? 'App' : 'Browser'} · since {date(client.created)}
          </div>
        </div>
        <button class="danger" onclick={() => revoke(client)}>
          {client.current ? 'Log out' : 'Remove'}
        </button>
      </li>
    {/each}
  </ul>
</section>

<style>
  h3 {
    margin: 1.25rem 0 0.25rem;
    font-size: 1rem;
  }

  input[type='checkbox'] {
    width: 1.4rem;
    height: 1.4rem;
    accent-color: var(--accent);
  }

  .after {
    width: auto;
  }

  .scale {
    font-size: 0.85rem;
    margin-top: 0.25rem;
  }

  p {
    margin: 0;
  }

  a {
    color: inherit;
  }
</style>
