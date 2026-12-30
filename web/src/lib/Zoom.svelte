<script lang="ts">
  // A picture over the whole window. A tap, Escape or going back closes it.
  import { onMount } from 'svelte';

  let { src, onclose }: { src: string; onclose: () => void } = $props();
  let dialog: HTMLDialogElement;

  onMount(() => {
    dialog.showModal();
    // An entry of its own, so that going back does not leave the page.
    let entry = true;
    history.pushState({ zoom: true }, '');
    const back = () => {
      entry = false;
      onclose();
    };
    window.addEventListener('popstate', back);
    return () => {
      window.removeEventListener('popstate', back);
      if (entry) history.back();
    };
  });
</script>

<dialog bind:this={dialog} aria-label="Cover" {onclose}>
  <button aria-label="Close" onclick={() => dialog.close()}><img {src} alt="Cover" /></button>
</dialog>

<style>
  dialog {
    width: 100vw;
    height: 100dvh;
    max-width: none;
    max-height: none;
    margin: 0;
    padding: 0;
    border: none;
    background: rgb(0 0 0 / 0.9);
  }

  button {
    display: block;
    width: 100%;
    height: 100%;
    padding: 0;
    border: none;
    border-radius: 0;
    background: none;
  }

  img {
    display: block;
    width: 100%;
    height: 100%;
    object-fit: contain;
  }
</style>
