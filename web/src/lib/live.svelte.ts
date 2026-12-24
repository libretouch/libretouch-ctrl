// The device's state, kept current by the API's event stream. Every resource
// arrives once when the stream opens and again whenever it changes, so the
// screens only read from here and never poll.

import { api, ApiError } from './api';
import { RESOURCE_NAMES, type Resources } from './types';

export type Connection = 'checking' | 'unauthenticated' | 'connected' | 'offline';

/** The server sends something at least every 15 seconds. */
const SILENCE_MS = 40_000;

class Live {
  connection = $state<Connection>('checking');
  resources = $state<Partial<Resources>>({});
  private source: EventSource | null = null;
  private retry: ReturnType<typeof setTimeout> | null = null;
  private watchdog: ReturnType<typeof setInterval> | null = null;
  private heard = 0;

  /** Find out whether this browser is enrolled, then follow the device. */
  async start(): Promise<void> {
    this.stop();
    this.connection = 'checking';
    try {
      await api.request('GET', '/bluetooth');
    } catch (error) {
      if (error instanceof ApiError && error.unauthenticated) {
        this.connection = 'unauthenticated';
        return;
      }
      this.connection = 'offline';
      this.schedule();
      return;
    }
    this.follow();
  }

  /**
   * Open the stream again, which brings every resource anew. For when the
   * page may have slept: a phone suspends hidden pages, and the connection
   * can be dead without the browser reporting it.
   */
  refresh(): void {
    if (this.source) this.follow();
    else if (this.retry) void this.start();
  }

  private follow(): void {
    this.stop();
    const source = new EventSource('/api/v1/events');
    this.source = source;
    this.heard = Date.now();
    this.watchdog = setInterval(() => {
      if (Date.now() - this.heard > SILENCE_MS) this.refresh();
    }, 5000);
    source.addEventListener('ping', () => {
      this.heard = Date.now();
      this.connection = 'connected';
    });
    for (const name of RESOURCE_NAMES) {
      source.addEventListener(name, (event) => {
        this.heard = Date.now();
        this.resources[name] = JSON.parse((event as MessageEvent<string>).data);
        this.connection = 'connected';
      });
    }
    source.onerror = () => {
      // The browser reconnects by itself while the server answers; a
      // closed stream means the credential is gone or the server is.
      if (source.readyState === EventSource.CLOSED) {
        this.connection = 'offline';
        void this.start();
      } else {
        this.connection = 'offline';
      }
    };
  }

  private schedule(): void {
    this.retry = setTimeout(() => void this.start(), 5000);
  }

  stop(): void {
    this.source?.close();
    this.source = null;
    if (this.retry) clearTimeout(this.retry);
    this.retry = null;
    if (this.watchdog) clearInterval(this.watchdog);
    this.watchdog = null;
  }
}

export const live = new Live();
