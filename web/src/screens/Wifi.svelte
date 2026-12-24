<script lang="ts">
  import { api } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { describe, notice } from '../lib/notice.svelte';
  import type { WifiNetwork } from '../lib/types';

  const wifi = $derived(live.resources.wifi);

  let networks = $state<WifiNetwork[] | null>(null);
  let scanning = $state(false);
  // The network whose form is open; an empty name is one to be typed in.
  let chosen = $state<WifiNetwork | null>(null);
  let ssid = $state('');
  let password = $state('');
  let joining = $state(false);
  let error = $state<string | null>(null);

  async function scan() {
    scanning = true;
    chosen = null;
    await notice.run(async () => {
      networks = await api.wifiNetworks();
    });
    scanning = false;
  }

  function choose(network: WifiNetwork) {
    chosen = chosen === network ? null : network;
    ssid = network.ssid;
    password = '';
    error = null;
  }

  async function join(event: SubmitEvent) {
    event.preventDefault();
    if (!chosen) return;
    joining = true;
    error = null;
    try {
      await api.joinWifi(ssid, password, chosen.ssid === '');
      notice.show(`Connected to ${ssid}`);
      chosen = null;
      networks = null;
      password = '';
    } catch (failure) {
      error = describe(failure);
    }
    joining = false;
  }

  async function forget(network: WifiNetwork) {
    await notice.run(async () => {
      await api.forgetWifi(network.ssid);
      networks = (networks ?? [])
        .map((other) => (other.ssid === network.ssid ? { ...other, saved: false } : other))
        .filter((other) => other.saved || other.signal !== null);
      chosen = null;
    });
  }

  const other: WifiNetwork = { ssid: '', signal: null, security: 'password', saved: false };

  const names = new Intl.DisplayNames(undefined, { type: 'region' });
  const countries =
    'AT AU BE BG BR CA CH CN CY CZ DE DK EE ES FI FR GB GR HR HU IE IL IN IS IT JP KR LI LT LU LV MT MX NL NO NZ PL PT RO SE SG SI SK TR TW UA US ZA'
      .split(' ')
      .map((code) => ({ code, name: names.of(code) ?? code }))
      .sort((a, b) => a.name.localeCompare(b.name));

  const strength = (signal: number) => (signal > -60 ? 'strong' : signal > -75 ? 'medium' : 'weak');

  function detail(network: WifiNetwork): string {
    const parts = [];
    if (network.ssid === wifi?.ssid) {
      parts.push(wifi.state === 'connected' ? 'connected' : 'connecting');
    } else if (network.saved) parts.push('saved');
    parts.push(network.signal === null ? 'out of range' : strength(network.signal));
    if (network.security === 'open') parts.push('no password');
    if (network.security === 'unsupported') parts.push('not supported');
    return parts.join(' · ');
  }
</script>

{#snippet form()}
  <form class="grow stack" onsubmit={join}>
    {#if chosen?.ssid === ''}
      <label class="stack">
        <span class="muted">Network name</span>
        <input type="text" bind:value={ssid} maxlength="32" autocapitalize="off" required />
      </label>
    {/if}
    {#if chosen?.security === 'password'}
      <label class="stack">
        <span class="muted">Password{chosen.ssid === '' ? ', if it has one' : ''}</span>
        <input
          type="password"
          bind:value={password}
          minlength="8"
          maxlength="63"
          autocomplete="off"
          required={chosen.ssid !== ''}
        />
      </label>
    {/if}
    {#if error}<p class="error">{error}</p>{/if}
    <div class="row">
      <button class="primary" type="submit" disabled={joining}>
        {joining ? 'Connecting…' : 'Connect'}
      </button>
      {#if chosen?.saved}
        <button class="danger" type="button" disabled={joining} onclick={() => chosen && forget(chosen)}>
          Forget
        </button>
      {/if}
    </div>
  </form>
{/snippet}

{#if wifi && wifi.state !== 'unavailable'}
  <section class="card stack">
    <h2>Wi-Fi</h2>
    {#if wifi.state === 'connected'}
      <p>Connected to <strong>{wifi.ssid}</strong>{wifi.address ? ` · ${wifi.address}` : ''}</p>
    {:else if wifi.state === 'connecting'}
      <p class="muted">Connecting{wifi.ssid ? ` to ${wifi.ssid}` : ''}…</p>
    {:else}
      <p class="muted">Not connected.</p>
    {/if}
    <label class="row spread">
      <span>Country</span>
      <select
        value={wifi.country ?? ''}
        onchange={(event) => {
          const country = event.currentTarget.value;
          void notice.run(() => api.setWifiCountry(country));
        }}
      >
        <option value="" disabled>Choose…</option>
        {#each countries as country (country.code)}
          <option value={country.code}>{country.name}</option>
        {/each}
      </select>
    </label>
    {#if !wifi.country}
      <p class="muted">Until the country is set, some 5 GHz networks may not be found.</p>
    {/if}
    {#if networks}
      <ul class="list">
        {#each networks as network (network.ssid)}
          <li>
            <button
              class="link grow"
              disabled={network.security === 'unsupported' || joining}
              onclick={() => choose(network)}
            >
              <span class="ellipsis">{network.ssid}</span>
              <span class="muted ellipsis">{detail(network)}</span>
            </button>
          </li>
          {#if chosen === network}<li>{@render form()}</li>{/if}
        {/each}
        <li>
          <button class="link grow" disabled={joining} onclick={() => choose(other)}>Other network…</button>
        </li>
        {#if chosen === other}<li>{@render form()}</li>{/if}
      </ul>
    {/if}
    <button disabled={scanning || joining} onclick={scan}>
      {scanning ? 'Looking for networks…' : networks ? 'Look again' : 'Choose a network'}
    </button>
  </section>
{/if}

<style>
  p {
    margin: 0;
  }
</style>
