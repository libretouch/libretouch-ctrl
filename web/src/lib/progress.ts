import type { Playback } from './types';

/** Where playback is `elapsed` ms after the device said so. */
export function positionAt(playback: Playback, length: number, elapsed: number): number {
  const gone = playback.status === 'playing' ? Math.max(0, elapsed) : 0;
  return Math.min((playback.position_ms ?? 0) + gone, length);
}
