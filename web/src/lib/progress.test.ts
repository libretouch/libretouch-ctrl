import { describe, expect, it } from 'vitest';
import { positionAt } from './progress';
import type { Playback, PlaybackStatus } from './types';

const at = (status: PlaybackStatus): Playback => ({
  status,
  source: 'phone',
  position_ms: 60_000,
  track: {
    id: null,
    title: 'Song',
    artist: null,
    album: null,
    station: null,
    artwork_url: null,
    duration_ms: 180_000,
    live: false,
  },
});

describe('positionAt', () => {
  it('goes on while playing, up to the end', () => {
    expect(positionAt(at('playing'), 180_000, 5000)).toBe(65_000);
    expect(positionAt(at('playing'), 180_000, 500_000)).toBe(180_000);
  });

  it('stands still otherwise', () => {
    expect(positionAt(at('paused'), 180_000, 5000)).toBe(60_000);
    expect(positionAt(at('buffering'), 180_000, 5000)).toBe(60_000);
  });
});
