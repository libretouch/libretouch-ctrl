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
    power: 'M12 3.1v8M7.2 6.24a7.5 7.5 0 1 0 9.6 0',
  };
  const sources = {
    bluetooth: 'M7.5 8l9 8L12 20V4l4.5 4-9 8',
    radio: 'M4 9h16v11H4zM7 9l10-5M15.5 14.5h.01M7 13h4M7 16h4',
    'network-server': 'M4 5h16v5H4zM4 14h16v5H4zM7.5 7.5h.01M7.5 16.5h.01',
    'audio-input-line': 'M12 3v5M9 8h6v7a3 3 0 0 1-6 0zM12 18v3',
  };
  /** The icon of a source, by the name that the speaker gives it. */
  export const sourceIcon = (name: string | null): IconName =>
    name !== null && name in sources ? (name as IconName) : 'volume';
  export type IconName = keyof typeof filled | keyof typeof outlined | keyof typeof sources;
  const paths: Record<string, string> = { ...filled, ...outlined, ...sources };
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
    flex: none;
    vertical-align: middle;
  }
</style>
