import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Api, ApiError } from '../lib/api';
import { fetcher } from './install';
import { Speaker } from './speaker';

describe('the simulated speaker', () => {
  let speaker: Speaker;
  let api: Api;
  const playback = () => speaker.read('playback');

  beforeEach(() => {
    vi.useFakeTimers();
    speaker = new Speaker();
    api = new Api(fetcher(speaker));
  });
  afterEach(() => vi.useRealTimers());

  it('starts in the middle of a song, and goes on to the next', () => {
    expect(playback()).toMatchObject({ status: 'playing', position_ms: 63_000 });
    vi.advanceTimersByTime(10_000);
    expect(playback().position_ms).toBe(73_000);
    vi.advanceTimersByTime(playback().track.duration_ms! - 73_000);
    expect(playback()).toMatchObject({ position_ms: 0, track: { title: 'Cold Boot Morning' } });
  });

  it('pauses, seeks and goes on', async () => {
    await api.transport('pause');
    vi.advanceTimersByTime(600_000);
    expect(playback()).toMatchObject({ status: 'paused', position_ms: 63_000 });
    await api.seek(100_000);
    await api.transport('play');
    vi.advanceTimersByTime(5000);
    expect(playback()).toMatchObject({ status: 'playing', position_ms: 105_000 });
    await api.transport('previous');
    expect(playback().track.title).toBe('Free Me Twice');
    await api.transport('next');
    expect(playback().track.title).toBe('Segfault Serenade');
  });

  it('plays every preset, and refuses the empty one', async () => {
    for (const { slot, source_id, availability } of speaker.read('presets')) {
      if (availability === 'empty') {
        await expect(api.activatePreset(slot)).rejects.toThrow(ApiError);
        continue;
      }
      await api.activatePreset(slot);
      vi.advanceTimersByTime(1000);
      expect(playback()).toMatchObject({ status: 'playing', source: source_id });
    }
  });

  it('activates every source, also from standby', async () => {
    for (const { id } of speaker.read('sources')) {
      await api.setPower('standby');
      expect(playback()).toMatchObject({ status: 'stopped', source: null });
      await api.activateSource(id);
      vi.advanceTimersByTime(2000);
      expect(speaker.read('power').mode).toBe('active');
      expect(playback()).toMatchObject({ status: 'playing', source: id });
      expect(speaker.read('sources').filter((source) => source.active).map((source) => source.id)).toEqual([id]);
      expect(speaker.read('sources').every((source) => source.connected || source.id !== id)).toBe(true);
    }
  });

  it('plays everything that can be browsed', async () => {
    for (const { id } of speaker.read('sources').filter((source) => source.browsable)) {
      for (const top of await api.browse(id)) {
        for (const { id: item, title } of await api.browse(id, top.container_path!)) {
          await api.play(id, item!);
          vi.advanceTimersByTime(1000);
          expect(playback().status).toBe('playing');
          expect([playback().track.title, playback().track.station]).toContain(title);
        }
      }
    }
  });

  it('has a cover of its own for every song', async () => {
    const seen = new Map<string, string>();
    const look = () => {
      const { title, artwork_url } = playback().track;
      expect(artwork_url).toMatch(/^data:image\/svg/);
      expect(seen.get(title!) ?? artwork_url).toBe(artwork_url);
      seen.set(title!, artwork_url!);
    };
    for (const { slot, availability } of speaker.read('presets')) {
      if (availability === 'empty') continue;
      await api.activatePreset(slot);
      vi.advanceTimersByTime(1000);
      for (let song = 0; song < 4; song++) {
        look();
        if (speaker.read('playback').source === 'dlna') await api.transport('next');
        else vi.advanceTimersByTime(45_000);
      }
    }
    // Two of them are played by a station too.
    expect(seen.size).toBe(11);
    expect(new Set(seen.values()).size).toBe(seen.size);
  });

  it('keeps stations', async () => {
    const mine = async () => (await api.browse('radio', 'mine')).map(({ title }) => title);
    const [found] = await api.search('radio', 'oldies');
    await api.saveItem('radio', 'mine', found.id!);
    const { id } = await api.addItem('radio', 'mine', 'My own', 'https://radio.example/own');
    await api.updateItem('radio', 'mine', id, { title: 'Renamed' });
    expect(await mine()).toEqual(['Idle Loop Radio', 'Kernel Panic FM', 'Bitrot Classics', 'Renamed']);
    await api.play('radio', id);
    vi.advanceTimersByTime(1000);
    expect(playback()).toMatchObject({ status: 'playing', track: { station: 'Renamed' } });
    await api.removeItem('radio', 'mine', found.id!);
    expect(await mine()).toEqual(['Idle Loop Radio', 'Kernel Panic FM', 'Renamed']);
  });

  it('assigns, swaps and clears presets', async () => {
    const titles = () => speaker.read('presets').map(({ title }) => title);
    await api.assignPreset(6, { source_id: 'radio', item_id: 'station:zeros', title: 'New', subtitle: null, artwork_url: null });
    await api.swapPresets(1, 6);
    await api.clearPreset(2);
    expect(titles()).toEqual(['New', null, 'Long Way to Userspace', 'Ripples in the Buffer', 'Bitrot Classics', 'Idle Loop Radio']);
  });

  it('has all settings', async () => {
    await api.rename('Kitchen');
    await api.setStandbyAfter(0);
    await api.setNight({ enabled: true });
    await api.setVolume({ level: 10 });
    await api.setSound({ bass: -3 });
    await api.setBluetoothStays(speaker.read('bluetooth').devices[0].address, true);
    await api.openBluetoothPairing();
    expect(speaker.resources).toMatchObject({
      device: { name: 'Kitchen' },
      power: { standby_after_s: 0 },
      night: { enabled: true, start: '22:00' },
      volume: { level: 10, muted: false },
      sound: { bass: -3 },
      bluetooth: { pairing: true, devices: [{ stay_connected: true }] },
    });
    const [client] = await api.clients();
    await expect(api.revoke(client.id)).rejects.toThrow('no login');
  });
});
