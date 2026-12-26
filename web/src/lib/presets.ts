import type { Preset } from './types';

/** The presets after two slots have exchanged what they have. */
export function swapped(presets: Preset[], one: number, other: number): Preset[] {
  const at = (slot: number) => presets.find((preset) => preset.slot === slot);
  return presets.map((preset) => {
    const from = preset.slot === one ? at(other) : preset.slot === other ? at(one) : preset;
    return { ...(from ?? preset), slot: preset.slot };
  });
}
