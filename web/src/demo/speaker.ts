// A speaker that only exists in the browser: it answers the API's requests
// and sends its events, so that the app can be tried without a device.

import type {
  Client, Item, Mode, Night, Preset, Resources, Sound, Source, Track, Volume,
} from '../lib/types';
import { bitrot, idle, office, panic, ripples, road, zeros } from './art';
import * as covers from './songs';

/** What the API answers with when it refuses. */
export class Refusal extends Error {
  constructor(readonly status: number, readonly type: string, detail: string) {
    super(detail);
  }
}

interface Song {
  title: string;
  artist: string;
  album: string;
  artwork_url: string;
  /** In seconds. */
  length: number;
}

interface Album {
  id: string;
  title: string;
  artist: string;
  artwork_url: string;
  songs: Song[];
}

interface Station {
  id: string;
  title: string;
  subtitle: string | null;
  artwork_url: string | null;
  url: string;
  /** What it plays: artists, titles and covers. */
  plays: [string, string, string][];
}

const album = (id: string, title: string, artist: string, artwork_url: string, songs: [string, number, string][]): Album => ({
  id, title, artist, artwork_url,
  songs: songs.map(([name, length, cover]) => ({ title: name, artist, album: title, artwork_url: cover, length })),
});

const ALBUMS = [
  album('album:road', 'Long Way to Userspace', 'The Dangling Pointers', road, [
    ['Segfault Serenade', 227, covers.segfaultSerenade],
    ['Cold Boot Morning', 194, covers.coldBootMorning],
    ['Page Fault Lullaby', 301, covers.pageFaultLullaby],
    ['Free Me Twice', 176, covers.freeMeTwice],
  ]),
  album('album:ripples', 'Ripples in the Buffer', 'Checksum Choir', ripples, [
    ['Forty-Eight Thousand Times a Second', 252, covers.fortyEight],
    ['Round the Ring', 208, covers.roundTheRing],
    ['Underrun Blues', 187, covers.underrunBlues],
  ]),
];
const PHONE = album('phone', 'Last Light in the Office', 'Tabs & Spaces', office, [
  ['It Works on My Machine', 215, covers.worksOnMyMachine],
  ['Merge Conflict of the Heart', 184, covers.mergeConflict],
  ['Never Deploy on Friday', 243, covers.fridayDeploy],
]);

const station = (id: string, title: string, subtitle: string, art: string, plays: Station['plays']): Station => ({
  id: `station:${id}`, title, subtitle, artwork_url: art, url: `https://radio.example/${id}`, plays,
});

const STATIONS = [
  station('idle', 'Idle Loop Radio', 'Ambient', idle, [
    ['The Sleepy Watchdogs', 'Nothing Left to Do', covers.nothingLeftToDo],
    ['Checksum Choir', 'Round the Ring', covers.roundTheRing],
  ]),
  station('panic', 'Kernel Panic FM', 'Rock', panic, [
    ['Stack Trace Orchestra', 'Not Syncing Tonight', covers.notSyncing],
    ['The Dangling Pointers', 'Segfault Serenade', covers.segfaultSerenade],
  ]),
  station('bitrot', 'Bitrot Classics', 'Oldies', bitrot, [
    ['Granny and the Diskettes', 'Please Insert Disk Two', covers.insertDiskTwo],
    ['The Parity Sisters', 'Even or Odd', covers.evenOrOdd],
  ]),
  station('zeros', 'Four Zeros Radio', 'Silence', zeros, [
    ['Nobody at All', 'Four Minutes of Zeros', covers.minutesOfZeros],
  ]),
];

const NOTHING: Track = {
  id: null, title: null, artist: null, album: null, station: null, artwork_url: null, duration_ms: null, live: false,
};

const RADIO = 'radio';
const SERVER = 'dlna';
const PHONE_SOURCE = 'phone';

function source(id: string, name: string, icon: string, can: Partial<Source> = {}): Source {
  return {
    id, name, icon, artwork_url: null, active: false, browsable: false, searchable: false, editable: false,
    can_next: false, can_previous: false, can_seek: false, connected: true, ...can,
  };
}

function item(id: string | null, title: string, more: Partial<Item> = {}): Item {
  return { id, title, subtitle: null, artwork_url: null, container_path: null, url: null, writable: false, ...more };
}

const missing = () => new Refusal(404, 'not-found', 'There is no such thing in the demo.');

export class Speaker {
  readonly resources: Resources;
  private readonly followers = new Set<(name: keyof Resources) => void>();
  private clients: Client[] = [
    { id: 'this', name: 'Demo', kind: 'browser', created: Date.now() / 1000, last_used: null, current: true },
  ];
  private mine: Station[] = [STATIONS[0], STATIONS[1]];
  private tuned = STATIONS[0];
  private queue = { album: ALBUMS[0], index: 0 };
  private phone = 0;
  private last = SERVER;
  /** When `position_ms` was right. */
  private told = Date.now();
  private timer: ReturnType<typeof setTimeout> | undefined;
  private added = 0;

  constructor() {
    this.resources = {
      device: {
        name: 'Living room', product: 'SoundTouch 20', variant: 'demo', version: 'demo', has_display: true, api_version: 1,
      },
      power: { mode: 'active', standby_after_s: 900 },
      night: { enabled: false, start: '22:00', end: '07:00', fade_min: 10, brightness: 20, volume: 50, time_zone: null },
      playback: { status: 'stopped', source: null, track: NOTHING, position_ms: null },
      volume: { level: 35, muted: false },
      sound: { bass: 0 },
      sources: [
        source(RADIO, 'Internet Radio', 'radio', { browsable: true, searchable: true, editable: true }),
        source(SERVER, 'Media server', 'network-server', { browsable: true, can_next: true, can_previous: true, can_seek: true }),
        source(PHONE_SOURCE, 'My phone', 'bluetooth', { can_next: true, can_previous: true, connected: false }),
        source('aux', 'Aux in', 'audio-input-line'),
      ],
      presets: [
        this.stationPreset(1, STATIONS[0]),
        this.stationPreset(2, STATIONS[1]),
        this.albumPreset(3, ALBUMS[0]),
        this.albumPreset(4, ALBUMS[1]),
        this.stationPreset(5, STATIONS[2]),
        { slot: 6, source_id: null, item_id: null, title: null, subtitle: null, artwork_url: null, availability: 'empty' },
      ],
      bluetooth: {
        pairing: false,
        devices: [{ address: '00:00:5E:00:53:01', name: 'My phone', connected: false, stay_connected: false }],
      },
      // Nobody should type a real password into a demo.
      wifi: { state: 'unavailable', ssid: null, address: null, country: null },
    };
    this.playSong(63_000);
  }

  /** Be told of every change; returns how to stop that. */
  follow(follower: (name: keyof Resources) => void): () => void {
    this.followers.add(follower);
    return () => this.followers.delete(follower);
  }

  /** A resource as it is now. */
  read<K extends keyof Resources>(name: K): Resources[K] {
    if (name === 'playback') this.catchUp();
    return this.resources[name];
  }

  private set<K extends keyof Resources>(name: K, value: Resources[K]) {
    this.resources[name] = value;
    for (const follower of this.followers) follower(name);
  }

  private change<K extends 'device' | 'power' | 'night' | 'volume' | 'sound' | 'bluetooth' | 'playback'>(
    name: K, change: Partial<Resources[K]>,
  ): Resources[K] {
    this.set(name, { ...this.resources[name], ...change });
    return this.resources[name];
  }

  // Playback -----------------------------------------------------------------

  private catchUp() {
    const { playback } = this.resources;
    const now = Date.now();
    if (playback.status === 'playing' && playback.position_ms !== null) {
      this.resources.playback = { ...playback, position_ms: playback.position_ms + now - this.told };
    }
    this.told = now;
  }

  private show(id: string, status: 'playing' | 'buffering', track: Track, position_ms: number | null) {
    this.last = id;
    this.told = Date.now();
    if (this.resources.power.mode !== 'active') this.change('power', { mode: 'active' });
    if (!this.resources.sources.find((other) => other.id === id)?.active) {
      this.set('sources', this.resources.sources.map((other) => ({ ...other, active: other.id === id })));
    }
    this.set('playback', { status, source: id, track, position_ms });
  }

  private after(ms: number, action: () => void) {
    clearTimeout(this.timer);
    this.timer = setTimeout(action, ms);
  }

  private playSong(position = 0) {
    const { album: { id, songs }, index } = this.queue;
    this.song(SERVER, `${id}#${index}`, songs[index], position);
  }

  private playPhone() {
    this.song(PHONE_SOURCE, null, PHONE.songs[this.phone], 0);
  }

  private song(id: string, item_id: string | null, { length, ...song }: Song, position: number) {
    const duration_ms = length * 1000;
    this.show(id, 'playing', { ...NOTHING, ...song, id: item_id, duration_ms }, position);
    this.after(duration_ms - position, () => this.skip(1));
  }

  private tune(to: Station, turn = 0) {
    this.tuned = to;
    const track = { ...NOTHING, id: to.id, station: to.title, artwork_url: to.artwork_url, live: true };
    const [artist, title, artwork_url] = to.plays[turn % to.plays.length] ?? [null, null, to.artwork_url];
    const play = () => {
      this.show(RADIO, 'playing', { ...track, artist, title, artwork_url }, null);
      if (to.plays.length > 1) this.after(45_000, () => this.tune(to, turn + 1));
    };
    if (turn > 0) return play();
    this.show(RADIO, 'buffering', track, null);
    this.after(900, play);
  }

  private skip(by: number) {
    const id = this.resources.playback.source;
    if (id === SERVER) {
      const { album: { songs }, index } = this.queue;
      this.queue.index = (index + by + songs.length) % songs.length;
      this.playSong();
    } else if (id === PHONE_SOURCE) {
      this.phone = (this.phone + by + PHONE.songs.length) % PHONE.songs.length;
      this.playPhone();
    } else {
      throw new Refusal(409, 'not-supported', 'This source cannot skip.');
    }
  }

  private pause() {
    this.catchUp();
    if (this.resources.playback.status === 'stopped') return;
    clearTimeout(this.timer);
    this.change('playback', { status: 'paused' });
  }

  private resume() {
    const { status, source: id, track, position_ms } = this.resources.playback;
    if (status === 'playing' || status === 'buffering') return;
    if (status !== 'paused' || !id) return this.activate(this.last);
    if (id === RADIO) return this.tune(this.tuned);
    this.told = Date.now();
    this.change('playback', { status: 'playing' });
    if (track.duration_ms !== null) this.after(track.duration_ms - (position_ms ?? 0), () => this.skip(1));
  }

  private seek(position_ms: number) {
    const { track } = this.resources.playback;
    if (this.resources.playback.source !== SERVER || track.duration_ms === null) {
      throw new Refusal(409, 'not-supported', 'This source cannot seek.');
    }
    this.told = Date.now();
    this.change('playback', { position_ms });
    if (this.resources.playback.status === 'playing') {
      this.after(track.duration_ms - position_ms, () => this.skip(1));
    }
  }

  private stop() {
    clearTimeout(this.timer);
    this.set('sources', this.resources.sources.map((other) => ({ ...other, active: false })));
    this.set('playback', { status: 'stopped', source: null, track: NOTHING, position_ms: null });
  }

  private power(mode: Mode) {
    if (mode === this.resources.power.mode) return;
    if (mode === 'active') return this.activate(this.last);
    this.stop();
    this.change('power', { mode });
  }

  private activate(id: string) {
    const chosen = this.resources.sources.find((other) => other.id === id);
    if (!chosen) throw missing();
    if (id === RADIO) return this.tune(this.tuned);
    if (id === SERVER) return this.playSong();
    if (id === 'aux') {
      clearTimeout(this.timer);
      return this.show(id, 'playing', { ...NOTHING, title: 'Aux in' }, null);
    }
    if (chosen.connected) return this.playPhone();
    this.show(id, 'buffering', NOTHING, null);
    this.after(1500, () => {
      this.set('sources', this.resources.sources.map((other) => (other.id === id ? { ...other, connected: true } : other)));
      this.change('bluetooth', { devices: this.resources.bluetooth.devices.map((phone) => ({ ...phone, connected: true })) });
      this.playPhone();
    });
  }

  private play(source_id: string, item_id: string) {
    if (source_id === RADIO) {
      const found = [...this.mine, ...STATIONS].find((other) => other.id === item_id);
      if (!found) throw missing();
      return this.tune(found);
    }
    const [id, index] = item_id.split('#');
    const found = ALBUMS.find((other) => other.id === id);
    if (source_id !== SERVER || !found) throw missing();
    this.queue = { album: found, index: Number(index ?? 0) };
    this.playSong();
  }

  // Lists --------------------------------------------------------------------

  private stationPreset(slot: number, { id, title, subtitle, artwork_url }: Station): Preset {
    return { slot, source_id: RADIO, item_id: id, title, subtitle, artwork_url, availability: 'available' };
  }

  private albumPreset(slot: number, { id, title, artist, artwork_url }: Album): Preset {
    return {
      slot, source_id: SERVER, item_id: id, title, subtitle: artist, artwork_url, availability: 'available',
    };
  }

  private browse(id: string, path: string): Item[] {
    if (id === RADIO) {
      const listed = (stations: Station[], writable: boolean) =>
        stations.map(({ id: item_id, title, subtitle, artwork_url, url }) =>
          item(item_id, title, { subtitle, artwork_url, writable, url: writable ? url : null }));
      if (path === 'mine') return listed(this.mine, true);
      if (path === 'all') return listed(STATIONS, false);
      return [
        item(null, 'My stations', { container_path: 'mine', writable: true }),
        item(null, 'All stations', { container_path: 'all' }),
      ];
    }
    if (id !== SERVER) throw missing();
    const open = ALBUMS.find((other) => other.id === path);
    if (open) {
      return open.songs.map(({ title, artist, artwork_url }, index) =>
        item(`${open.id}#${index}`, title, { subtitle: artist, artwork_url }));
    }
    return ALBUMS.map(({ id: item_id, title, artist, artwork_url }) =>
      item(item_id, title, { subtitle: artist, artwork_url, container_path: item_id }));
  }

  private search(text: string): Item[] {
    const wanted = text.toLowerCase();
    return this.browse(RADIO, 'all').filter(({ title, subtitle }) => `${title} ${subtitle}`.toLowerCase().includes(wanted));
  }

  private addStation({ item_id, title, url }: { item_id?: string; title?: string; url?: string }): { id: string } {
    const known = STATIONS.find((other) => other.id === item_id);
    const id = known?.id ?? `station:own-${++this.added}`;
    if (known) {
      if (!this.mine.includes(known)) this.mine = [...this.mine, known];
    } else {
      this.mine = [...this.mine, { id, title: title ?? '', subtitle: null, artwork_url: null, url: url ?? '', plays: [] }];
    }
    return { id };
  }

  private assign(preset: Preset) {
    this.set('presets', this.resources.presets.map((other) => (other.slot === preset.slot ? preset : other)));
  }

  private preset(slot: number): Preset {
    const found = this.resources.presets.find((other) => other.slot === slot);
    if (!found) throw missing();
    return found;
  }

  // Requests -----------------------------------------------------------------

  /** Answer a request to `path`, which is below the API's base and may have a query. */
  answer(method: string, path: string, body: any = {}): unknown {
    const url = new URL(path, 'http://speaker.invalid');
    const [kind, id = '', what = '', which = ''] = url.pathname.slice(1).split('/').map(decodeURIComponent);
    const query = (name: string) => url.searchParams.get(name) ?? '';

    if (method === 'GET' && !id && kind in this.resources) return this.read(kind as keyof Resources);

    switch (`${method} ${kind}`) {
      case 'PATCH device':
        return this.change('device', { name: String(body.name) });
      case 'PUT power':
        return this.power(body.mode as Mode);
      case 'PATCH power':
        return this.change('power', { standby_after_s: Number(body.standby_after_s) });
      case 'PATCH night':
        return this.change('night', body as Partial<Night>);
      case 'PATCH volume':
        return this.change('volume', body as Partial<Volume>);
      case 'PATCH sound':
        return this.change('sound', body as Partial<Sound>);

      case 'POST playback':
        if (id === 'play') return this.resume();
        if (id === 'pause') return this.pause();
        if (id === 'stop') return this.stop();
        if (id === 'next') return this.skip(1);
        if (id === 'previous') return this.skip(-1);
        if (id === 'seek') return this.seek(Number(body.position_ms));
        break;

      case 'GET sources':
        if (what === 'items') return this.browse(id, query('path'));
        if (what === 'search') return this.search(query('q'));
        break;
      case 'POST sources':
        if (what === 'activate') return this.activate(id);
        if (what === 'items') return which === 'play' ? this.play(id, String(body.item_id)) : this.addStation(body);
        break;
      case 'PATCH sources':
        this.mine = this.mine.map((other) => (other.id === which ? { ...other, ...body } : other));
        return;
      case 'DELETE sources':
        this.mine = this.mine.filter((other) => other.id !== which);
        return;

      case 'PUT presets': {
        const { source_id, item_id, title = null, subtitle = null, artwork_url = null } = body;
        const preset: Preset = { slot: Number(id), source_id, item_id, title, subtitle, artwork_url, availability: 'available' };
        this.assign(preset);
        return preset;
      }
      case 'DELETE presets':
        return this.assign({
          slot: Number(id), source_id: null, item_id: null, title: null, subtitle: null, artwork_url: null, availability: 'empty',
        });
      case 'POST presets': {
        const preset = this.preset(Number(id));
        if (what === 'swap') {
          const other = this.preset(Number(body.with));
          this.assign({ ...other, slot: preset.slot });
          return this.assign({ ...preset, slot: other.slot });
        }
        if (!preset.source_id || !preset.item_id) throw new Refusal(409, 'empty-preset', 'This preset is empty.');
        return this.play(preset.source_id, preset.item_id);
      }

      case 'POST bluetooth':
        this.change('bluetooth', { pairing: true });
        setTimeout(() => this.change('bluetooth', { pairing: false }), 60_000);
        return;
      case 'PATCH bluetooth':
        this.change('bluetooth', {
          devices: this.resources.bluetooth.devices.map((phone) => (phone.address === what ? { ...phone, ...body } : phone)),
        });
        return;

      case 'GET clients':
        return this.clients;
      case 'DELETE clients':
        throw new Refusal(409, 'demo', 'There is no login in the demo.');
    }
    throw new Refusal(404, 'demo', 'The demo cannot do that.');
  }
}
