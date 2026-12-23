<script lang="ts">
  import { onDestroy } from 'svelte';
  import { api } from '../lib/api';
  import { describe } from '../lib/notice.svelte';
  import type { Device } from '../lib/types';

  let { onconnected }: { onconnected: () => void } = $props();

  let device = $state<Device | null>(null);
  let name = $state(guessName());
  let phase = $state<'idle' | 'waiting' | 'rejected' | 'expired'>('idle');
  let code = $state('');
  let error = $state<string | null>(null);
  let enrollment: string | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;

  function guessName(): string {
    const agent = navigator.userAgent;
    if (/iPhone/.test(agent)) return 'iPhone';
    if (/iPad/.test(agent)) return 'iPad';
    if (/Android/.test(agent)) return 'Android browser';
    if (/Mac OS X/.test(agent)) return 'Mac';
    if (/Windows/.test(agent)) return 'Windows PC';
    return 'Browser';
  }

  api.device().then(
    (value) => (device = value),
    () => {},
  );

  async function connect() {
    error = null;
    try {
      const created = await api.enroll(name.trim() || 'Browser');
      enrollment = created.id;
      code = created.code;
      phase = 'waiting';
      poll();
    } catch (failure) {
      error = describe(failure);
    }
  }

  function poll() {
    timer = setTimeout(async () => {
      if (!enrollment) return;
      try {
        const { state } = await api.enrollment(enrollment);
        if (state === 'confirmed') {
          enrollment = null;
          onconnected();
          return;
        }
        if (state === 'rejected' || state === 'expired') {
          enrollment = null;
          phase = state;
          return;
        }
      } catch (failure) {
        error = describe(failure);
        phase = 'idle';
        enrollment = null;
        return;
      }
      poll();
    }, 1000);
  }

  async function cancel() {
    if (timer) clearTimeout(timer);
    if (enrollment) await api.cancelEnrollment(enrollment).catch(() => {});
    enrollment = null;
    phase = 'idle';
  }

  onDestroy(() => {
    if (timer) clearTimeout(timer);
  });
</script>

<main class="connect">
  <div class="card stack">
    <h1>{device?.name || 'libretouch'}</h1>
    {#if device?.product}<p class="muted">{device.product}</p>{/if}

    {#if phase === 'waiting'}
      <p>Press the <strong>AUX</strong> button on the speaker to allow this browser.</p>
      {#if device?.has_display}
        <p class="muted">The speaker's display shows this code:</p>
      {:else}
        <p class="muted">Code:</p>
      {/if}
      <p class="code">{code}</p>
      <p class="muted">The power button denies. The request ends after a minute.</p>
      <button onclick={cancel}>Cancel</button>
    {:else}
      {#if phase === 'rejected'}
        <p class="error">The request was denied on the speaker.</p>
      {:else if phase === 'expired'}
        <p class="error">Nobody answered on the speaker in time.</p>
      {/if}
      <p>To control this speaker from this browser, connect it once. You will
        confirm it on the speaker itself.</p>
      <label class="stack">
        <span class="muted">Name for this browser</span>
        <input type="text" bind:value={name} maxlength="64" />
      </label>
      <button class="primary" onclick={connect} disabled={!name.trim()}>Connect</button>
    {/if}
    {#if error}<p class="error">{error}</p>{/if}
  </div>
</main>

<style>
  .connect {
    max-width: 26rem;
    margin: 0 auto;
    padding: 12vh 1rem 2rem;
  }

  .code {
    font-size: 2.4rem;
    letter-spacing: 0.3rem;
    font-variant-numeric: tabular-nums;
    font-weight: 600;
    margin: 0;
  }
</style>
