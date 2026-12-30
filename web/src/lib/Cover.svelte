<script lang="ts">
  import Zoom from './Zoom.svelte';

  // A cover or logo. Not every address a source names has a picture, and an
  // empty frame is worse than none.
  interface Props {
    src: string | null | undefined;
    small?: boolean;
    /** Fill what it is in, without cutting anything off. */
    fill?: boolean;
    /** The background of what it is in, fading out downwards. A tap zooms. */
    large?: boolean;
  }
  let { src, small = false, fill = false, large = false }: Props = $props();
  let missing = $state<string | null>(null);
  let zoomed = $state(false);
</script>

{#snippet picture()}
  <img class={{ small, fill, large }} {src} alt="" loading="lazy" draggable="false" onerror={() => (missing = src ?? null)} />
{/snippet}

{#if src && src !== missing}
  {#if large}
    <div class="cover">
      <button aria-label="Show the cover larger" onclick={() => (zoomed = true)}>
        {@render picture()}
      </button>
    </div>
    {#if zoomed}
      <Zoom {src} onclose={() => (zoomed = false)} />
    {/if}
  {:else}
    {@render picture()}
  {/if}
{/if}

<style>
  img {
    width: 100%;
    max-width: 18rem;
    aspect-ratio: 1;
    object-fit: cover;
    border-radius: 10px;
    display: block;
    margin: 0 auto;
  }

  img.small {
    width: 40px;
    height: 40px;
    margin: 0;
    border-radius: 6px;
  }

  /* It ends below its frame, behind the text there. */
  .cover {
    position: absolute;
    inset: 0 0 -7rem;
    mask-image: linear-gradient(#000 40%, rgb(0 0 0 / 0.25) calc(100% - 7rem), transparent);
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

  img.large {
    height: 100%;
    max-width: none;
    border-radius: 0;
  }

  /* Many logos are transparent, and made for a light page. */
  img.fill {
    position: absolute;
    inset: 0;
    height: 100%;
    max-width: none;
    object-fit: contain;
    border-radius: 0;
    background: #fff;
  }
</style>
