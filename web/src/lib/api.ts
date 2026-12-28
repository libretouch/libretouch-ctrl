// A thin client of the device's REST API. The browser is authenticated by
// its HttpOnly session cookie, which the page never sees; every request that
// changes something carries the header the server requires of cookie
// requests.

import type {
  Client,
  Device,
  EnrollmentCreated,
  EnrollmentState,
  Item,
  Mode,
  Night,
  Preset,
  Sound,
  Volume,
  Wifi,
  WifiNetwork,
} from './types';

export const BASE = '/api/v1';

/** An error the API reported: an RFC 9457 problem, or a transport failure. */
export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly type: string,
    detail?: string,
  ) {
    super(detail ?? type);
  }

  get unauthenticated(): boolean {
    return this.status === 401;
  }
}

type Fetch = typeof fetch;

/** Turn a non-success response into an ApiError. */
export async function problem(response: Response): Promise<ApiError> {
  try {
    const body = (await response.json()) as { type?: string; detail?: string };
    return new ApiError(response.status, body.type ?? 'error', body.detail);
  } catch {
    return new ApiError(response.status, 'error', response.statusText);
  }
}

export class Api {
  constructor(private readonly fetcher: Fetch = (...args) => fetch(...args)) {}

  async request<T>(method: string, path: string, body?: unknown): Promise<T> {
    const headers: Record<string, string> = { Accept: 'application/json' };
    if (method !== 'GET') headers['X-Requested-With'] = 'libretouch';
    if (body !== undefined) headers['Content-Type'] = 'application/json';
    let response: Response;
    try {
      response = await this.fetcher(BASE + path, {
        method,
        headers,
        credentials: 'same-origin',
        body: body === undefined ? undefined : JSON.stringify(body),
      });
    } catch (error) {
      throw new ApiError(0, 'network', String(error));
    }
    if (!response.ok) throw await problem(response);
    // A 202 may or may not have a body: an enrollment's carries its code.
    const text = await response.text();
    return (text ? JSON.parse(text) : undefined) as T;
  }

  device = () => this.request<Device>('GET', '/device');
  rename = (name: string) => this.request<Device>('PATCH', '/device', { name });
  setPower = (mode: Exclude<Mode, 'starting'>) =>
    this.request<unknown>('PUT', '/power', { mode });
  setStandbyAfter = (standby_after_s: number) =>
    this.request<unknown>('PATCH', '/power', { standby_after_s });
  setNight = (change: Partial<Night>) => this.request<Night>('PATCH', '/night', change);
  transport = (action: 'play' | 'pause' | 'stop' | 'next' | 'previous') =>
    this.request<void>('POST', `/playback/${action}`);
  seek = (position_ms: number) =>
    this.request<void>('POST', '/playback/seek', { position_ms });
  setVolume = (change: Partial<Volume>) =>
    this.request<Volume>('PATCH', '/volume', change);
  setSound = (change: Partial<Sound>) => this.request<Sound>('PATCH', '/sound', change);
  activateSource = (id: string) =>
    this.request<void>('POST', `/sources/${encodeURIComponent(id)}/activate`);
  browse = (id: string, path = '') =>
    this.request<Item[]>(
      'GET',
      `/sources/${encodeURIComponent(id)}/items?path=${encodeURIComponent(path)}`,
    );
  search = (id: string, q: string) =>
    this.request<Item[]>(
      'GET',
      `/sources/${encodeURIComponent(id)}/search?q=${encodeURIComponent(q)}`,
    );
  play = (id: string, item_id: string) =>
    this.request<void>('POST', `/sources/${encodeURIComponent(id)}/items/play`, {
      item_id,
    });
  /** Copy an item of the source into one of its writable lists. */
  saveItem = (id: string, path: string, item_id: string) =>
    this.request<{ id: string }>('POST', this.items(id), { path, item_id });
  addItem = (id: string, path: string, title: string, url: string) =>
    this.request<{ id: string }>('POST', this.items(id), { path, title, url });
  updateItem = (
    id: string,
    path: string,
    item_id: string,
    change: { title?: string; url?: string },
  ) => this.request<void>('PATCH', this.item(id, path, item_id), change);
  removeItem = (id: string, path: string, item_id: string) =>
    this.request<void>('DELETE', this.item(id, path, item_id));
  private items = (id: string) => `/sources/${encodeURIComponent(id)}/items`;
  private item = (id: string, path: string, item_id: string) =>
    `${this.items(id)}/${encodeURIComponent(item_id)}?path=${encodeURIComponent(path)}`;
  assignPreset = (slot: number, preset: Omit<Preset, 'slot' | 'availability'>) =>
    this.request<Preset>('PUT', `/presets/${slot}`, {
      source_id: preset.source_id,
      item_id: preset.item_id,
      title: preset.title ?? undefined,
      subtitle: preset.subtitle ?? undefined,
      artwork_url: preset.artwork_url ?? undefined,
    });
  clearPreset = (slot: number) => this.request<void>('DELETE', `/presets/${slot}`);
  activatePreset = (slot: number) =>
    this.request<void>('POST', `/presets/${slot}/activate`);
  swapPresets = (slot: number, other: number) =>
    this.request<void>('POST', `/presets/${slot}/swap`, { with: other });
  openBluetoothPairing = () => this.request<void>('POST', '/bluetooth/pairing');
  setBluetoothStays = (address: string, stay_connected: boolean) =>
    this.request<void>('PATCH', `/bluetooth/devices/${encodeURIComponent(address)}`, {
      stay_connected,
    });
  wifiNetworks = () => this.request<WifiNetwork[]>('GET', '/wifi/networks');
  joinWifi = (ssid: string, password: string, hidden: boolean) =>
    this.request<void>('POST', '/wifi/connect', { ssid, password, hidden });
  forgetWifi = (ssid: string) =>
    this.request<void>('DELETE', `/wifi/networks/${encodeURIComponent(ssid)}`);
  setWifiCountry = (country: string) => this.request<Wifi>('PATCH', '/wifi', { country });
  clients = () => this.request<Client[]>('GET', '/clients');
  revoke = (id: string) => this.request<void>('DELETE', `/clients/${encodeURIComponent(id)}`);
  enroll = (name: string) =>
    this.request<EnrollmentCreated>('POST', '/enrollments', { name, kind: 'browser' });
  enrollment = (id: string) =>
    this.request<{ state: EnrollmentState }>('GET', `/enrollments/${encodeURIComponent(id)}`);
  cancelEnrollment = (id: string) =>
    this.request<void>('DELETE', `/enrollments/${encodeURIComponent(id)}`);
}

export const api = new Api();

/** `mm:ss` (or `h:mm:ss`) for a duration in ms. */
export function clock(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = String(total % 60).padStart(2, '0');
  return hours > 0
    ? `${hours}:${String(minutes).padStart(2, '0')}:${seconds}`
    : `${minutes}:${seconds}`;
}
