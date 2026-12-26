<script lang="ts">
  // A cover or logo. Not every address a source names has a picture, and an
  // empty frame is worse than none.
  interface Props {
    src: string | null | undefined;
    small?: boolean;
    /** Fill what it is in, without cutting anything off. */
    fill?: boolean;
  }
  let { src, small = false, fill = false }: Props = $props();
  let missing = $state<string | null>(null);
</script>

{#if src && src !== missing}
  <img class={{ small, fill }} {src} alt="" loading="lazy" draggable="false" onerror={() => (missing = src)} />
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
