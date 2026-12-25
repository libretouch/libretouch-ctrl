<script lang="ts">
  // A cover or logo. Not every address a source names has a picture, and an
  // empty frame is worse than none.
  let { src, small = false }: { src: string | null | undefined; small?: boolean } = $props();
  let missing = $state<string | null>(null);
</script>

{#if src && src !== missing}
  <img class={{ small }} {src} alt="" loading="lazy" onerror={() => (missing = src)} />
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
</style>
