// The API's representations; see docs/openapi.yaml.

export interface Device {
  name: string;
  product: string;
  variant: string;
  version: string;
  has_display: boolean;
  api_version: number;
}

export type Mode = 'starting' | 'active' | 'standby';

export interface Power {
  mode: Mode;
  /** Seconds without playback before standby; 0 for never. */
  standby_after_s: number;
}

export interface Night {
  enabled: boolean;
  /** HH:MM in the time zone. */
  start: string;
  end: string;
  fade_min: number;
  /** Percent of the usual brightness. */
  brightness: number;
  /** What full volume stands for, in percent. */
  volume: number;
  time_zone: string | null;
}

export type PlaybackStatus = 'stopped' | 'playing' | 'paused' | 'buffering';

export interface Track {
  id: string | null;
  title: string | null;
  artist: string | null;
  album: string | null;
  station: string | null;
  artwork_url: string | null;
  duration_ms: number | null;
  live: boolean;
}

export interface Playback {
  status: PlaybackStatus;
  source: string | null;
  track: Track;
  position_ms: number | null;
}

export interface Volume {
  level: number;
  muted: boolean;
}

export interface Sound {
  bass: number;
}

export interface Source {
  id: string;
  name: string;
  icon: string | null;
  artwork_url: string | null;
  active: boolean;
  browsable: boolean;
  searchable: boolean;
  editable: boolean;
  can_next: boolean;
  can_previous: boolean;
  can_seek: boolean;
  connected: boolean;
}

export interface Item {
  id: string | null;
  title: string;
  subtitle: string | null;
  artwork_url: string | null;
  container_path: string | null;
  url: string | null;
  writable: boolean;
}

export type Availability = 'available' | 'unavailable' | 'empty';

export interface Preset {
  slot: number;
  source_id: string | null;
  item_id: string | null;
  title: string | null;
  subtitle: string | null;
  artwork_url: string | null;
  availability: Availability;
}

export interface BluetoothDevice {
  address: string;
  name: string;
  connected: boolean;
  stay_connected: boolean;
}

export interface Bluetooth {
  pairing: boolean;
  devices: BluetoothDevice[];
}

export interface Wifi {
  state: 'unavailable' | 'disconnected' | 'connecting' | 'connected';
  ssid: string | null;
  address: string | null;
  country: string | null;
}

export interface WifiNetwork {
  ssid: string;
  signal: number | null;
  security: 'open' | 'password' | 'unsupported';
  saved: boolean;
}

export interface Client {
  id: string;
  name: string;
  kind: 'app' | 'browser';
  created: number;
  last_used: number | null;
  current: boolean;
}

export interface EnrollmentCreated {
  id: string;
  code: string;
  expires_in_s: number;
}

export type EnrollmentState = 'pending' | 'confirmed' | 'rejected' | 'expired';

/** Every resource the event stream carries, by event name. */
export interface Resources {
  device: Device;
  power: Power;
  night: Night;
  playback: Playback;
  volume: Volume;
  sound: Sound;
  sources: Source[];
  presets: Preset[];
  bluetooth: Bluetooth;
  wifi: Wifi;
}

export const RESOURCE_NAMES = [
  'device',
  'power',
  'night',
  'playback',
  'volume',
  'sound',
  'sources',
  'presets',
  'bluetooth',
  'wifi',
] as const satisfies readonly (keyof Resources)[];
