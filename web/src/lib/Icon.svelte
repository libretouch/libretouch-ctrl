<script module lang="ts">
  // Drawn rather than typed: phones render many symbol characters as emoji.
  const filled = {
    play: 'M8 5v14l11-7z',
    pause: 'M7 5h4v14H7zM13 5h4v14h-4z',
    previous: 'M6 5h2.5v14H6zM19 5v14l-9.5-7z',
    next: 'M15.5 5H18v14h-2.5zM5 5v14l9.5-7z',
  };
  const outlined = {
    volume: 'M4 9.5v5h3.5L12 19V5L7.5 9.5zM15.5 9a4.2 4.2 0 0 1 0 6M18 6.5a7.8 7.8 0 0 1 0 11',
    muted: 'M4 9.5v5h3.5L12 19V5L7.5 9.5zM16 9.5l5 5M21 9.5l-5 5',
    add: 'M12 5v14M5 12h14',
    edit: 'M5 19l1-4L16.5 4.5l3 3L9 18zM14 7l3 3',
    star: 'M12 4l2.5 5.2 5.7.8-4.1 4 1 5.7-5.1-2.7-5.1 2.7 1-5.7-4.1-4 5.7-.8z',
    remove: 'M6 6l12 12M18 6L6 18',
    power: 'M12 3.5v8M7.2 6.6a7.5 7.5 0 1 0 9.6 0',
  };
  export type IconName = keyof typeof filled | keyof typeof outlined;
  const paths: Record<string, string> = { ...filled, ...outlined };
</script>

<script lang="ts">
  let { name }: { name: IconName } = $props();
  const solid = $derived(name in filled);
</script>

<svg
  viewBox="0 0 24 24"
  width="1.25em"
  height="1.25em"
  aria-hidden="true"
  fill={solid ? 'currentColor' : 'none'}
  stroke={solid ? 'none' : 'currentColor'}
  stroke-width="1.8"
  stroke-linecap="round"
  stroke-linejoin="round"
>
  <path d={paths[name]} />
</svg>

<style>
  svg {
    display: inline-block;
    vertical-align: middle;
  }
</style>
