import { expect, test } from 'vitest';
import { swapped } from './presets';
import type { Preset } from './types';

const preset = (slot: number, item: string | null): Preset => ({
  slot,
  source_id: item && 'radio',
  item_id: item,
  title: item,
  subtitle: null,
  artwork_url: null,
  availability: item ? 'available' : 'empty',
});

test('two slots exchange what they have and keep their numbers', () => {
  const before = [preset(1, 'a'), preset(2, 'b'), preset(3, null)];
  expect(swapped(before, 1, 2)).toEqual([preset(1, 'b'), preset(2, 'a'), preset(3, null)]);
  expect(swapped(before, 1, 3)).toEqual([preset(1, null), preset(2, 'b'), preset(3, 'a')]);
  expect(before[0]).toEqual(preset(1, 'a'));
});
